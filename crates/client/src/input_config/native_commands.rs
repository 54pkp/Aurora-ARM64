//! Bounded ordinary native pad commands. No text, scripts, key injection,
//! executable commands, layouts or inherited VDF code enter this bank.
use super::{NativeSource, NativeTarget};
use serde::{Deserialize, Serialize, de::{self, MapAccess, Visitor}};
use std::{collections::BTreeMap, fmt};

// A program is scoped to a raw preset key and position, never its caption or
// a filtered UI row. VDF field lookup is ASCII case-insensitive and preserves
// duplicates; do not skip a differently spelled or malformed preset.
pub(super) fn unique_program_preset_at(doc: &super::LayoutDocument, key: &str, index: usize) -> bool {
    let mappings = doc.mappings();
    for (_, raw) in mappings.iter().filter(|(field, _)| field.eq_ignore_ascii_case("action_layers")) {
        let Some(layers) = raw.as_obj() else { return false; };
        if layers.iter().any(|(layer, _)| layer.eq_ignore_ascii_case(key)) { return false; }
    }
    let mut found = false;
    for (position, (_, raw)) in mappings.iter()
        .filter(|(field, _)| field.eq_ignore_ascii_case("preset")).enumerate()
    {
        let Some(preset) = raw.as_obj() else { return false; };
        let mut names = preset.iter().filter(|(field, _)| field.eq_ignore_ascii_case("name"));
        let Some(name) = names.next().and_then(|(_, value)| value.as_str()) else { return false; };
        if names.next().is_some() || name.is_empty() { return false; }
        if name.eq_ignore_ascii_case(key) {
            if found || position != index || name != key { return false; }
            found = true;
        }
    }
    found
}

pub const MAX_NATIVE_COMMANDS: usize = 4;
pub const MAX_NATIVE_SUBCOMMANDS: usize = 3;

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum NativeActivator {
    Press,
    LongPress { hold_ms: u16 },
    DoublePress { window_ms: u16 },
    HoldRepeat { period_ms: u16 },
}

impl NativeActivator {
    pub fn valid(self) -> bool {
        match self {
            Self::Press => true,
            Self::LongPress { hold_ms } => (150..=2000).contains(&hold_ms),
            Self::DoublePress { window_ms } => (100..=600).contains(&window_ms),
            Self::HoldRepeat { period_ms } => (80..=1000).contains(&period_ms),
        }
    }
}

/// The subcommands are ordered, simultaneous contributions on the main
/// command's activation (a press/chord), not arbitrary executable sequences.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NativeCommand {
    pub id: u32,
    pub target: NativeTarget,
    pub activator: NativeActivator,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub subcommands: Vec<NativeTarget>,
}

impl NativeCommand {
    pub fn valid(&self) -> bool {
        self.id != 0 && self.target != NativeTarget::Unbound && self.activator.valid()
            && self.subcommands.len() <= MAX_NATIVE_SUBCOMMANDS
            && self.subcommands.iter().enumerate().all(|(i, target)|
                *target != NativeTarget::Unbound && *target != self.target
                    && !self.subcommands[..i].contains(target))
    }
    pub fn targets(&self) -> impl Iterator<Item = NativeTarget> + '_ {
        std::iter::once(self.target).chain(self.subcommands.iter().copied())
    }
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NativeCommandProgram {
    pub commands: Vec<NativeCommand>,
}
impl NativeCommandProgram {
    pub fn valid(&self) -> bool {
        (1..=MAX_NATIVE_COMMANDS).contains(&self.commands.len())
            && self.commands.iter().enumerate().all(|(i, cmd)|
                cmd.valid() && !self.commands[..i].iter().any(|old| old.id == cmd.id))
    }
    pub fn has_target(&self, target: NativeTarget) -> bool {
        self.commands.iter().any(|cmd| cmd.targets().any(|t| t == target))
    }
}

pub type NativeCommandBank = BTreeMap<NativeSource, NativeCommandProgram>;

/// Duplicate explicit source keys and oversized banks are rejected when
/// deserializing the typed bank. The existing file boundary is already
/// bounded; validation also runs after projection from the JSON document.
pub(super) fn deserialize_bank<'de, D: serde::Deserializer<'de>>(d: D) -> Result<NativeCommandBank, D::Error> {
    struct BankVisitor;
    impl<'de> Visitor<'de> for BankVisitor {
        type Value = NativeCommandBank;
        fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result { f.write_str("bounded native command bank") }
        fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
            let mut bank = BTreeMap::new();
            while let Some((source, program)) = map.next_entry::<NativeSource, NativeCommandProgram>()? {
                if bank.len() >= NativeSource::COUNT || !program.valid() || bank.insert(source, program).is_some() {
                    return Err(de::Error::custom("invalid native command bank"));
                }
            }
            Ok(bank)
        }
    }
    d.deserialize_map(BankVisitor)
}

/// Explicit editor operation. Inherit and Unbound are deliberately distinct.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum NativeCommandEdit {
    Inherit,
    Unbound,
    Program(NativeCommandProgram),
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn m26o_native_scope_rejects_shadow_preset_and_layer_aliases_at_original_index() {
        use crate::input_config::{ActionProof, BindingChoice, LayoutDocument, independently_scoped_identity,
            selected_display_document};
        let selected = |before: &str, after: &str| {
            let text = format!(r#""controller_mappings" {{
                {before} "preset" {{ "name" "Foot" "id" "0" }} {after}
            }}"#);
            let (document, sets, digest) = selected_display_document(LayoutDocument::parse(&text).unwrap());
            let i = sets.iter().position(|s| s.name == "Foot").unwrap();
            let proof = ActionProof { gyro_layers: Default::default(), app: 42, account: 7,
                revision: 0, choice: BindingChoice::Auto, document, digest, sets,
                steam_root: Default::default(), install_dir: Default::default() };
            independently_scoped_identity(&proof, &serde_json::json!({"id": "fixture"}), i)
        };
        assert!(selected("", "").is_some());
        assert!(selected(r#""preset" { "name" "Wheel" }"#, "").is_some());
        assert!(selected("", r#""Preset" { "name" "Wheel" }"#).is_some());
        for (before, after) in [
            (r#""Preset" { "name" "Wheel" }"#, ""),
            ("", r#""Preset" { "name" "Foot" }"#),
            ("", r#""preset" { "name" "foot" }"#),
            ("", r#""preset" { "name" "Wheel" "NAME" "Foot" }"#),
            (r#""preset" "not an object""#, ""),
            ("", r#""action_layers" {} "Action_Layers" { "foot" {} }"#),
        ] {
            assert!(selected(before, after).is_none(), "{before} / {after}");
        }
    }

    #[test]
    fn w52_native_command_decode_rejects_unknown_target_limits_and_duplicate_ids() {
        let command = NativeCommand { id: 1, target: NativeTarget::A,
            activator: NativeActivator::LongPress { hold_ms: 300 }, subcommands: vec![NativeTarget::B] };
        let program = NativeCommandProgram { commands: vec![command.clone()] };
        assert!(program.valid());
        assert_eq!(serde_json::from_value::<NativeCommandProgram>(serde_json::to_value(&program).unwrap()).unwrap(), program);
        for invalid in [
            NativeCommandProgram { commands: vec![] },
            NativeCommandProgram { commands: vec![command.clone(); MAX_NATIVE_COMMANDS + 1] },
            NativeCommandProgram { commands: vec![command.clone(), command.clone()] },
            NativeCommandProgram { commands: vec![NativeCommand { id: 0, ..command.clone() }] },
            NativeCommandProgram { commands: vec![NativeCommand { activator: NativeActivator::HoldRepeat { period_ms: 0 }, ..command.clone() }] },
            NativeCommandProgram { commands: vec![NativeCommand { subcommands: vec![NativeTarget::A], ..command.clone() }] },
        ] { assert!(!invalid.valid()); }
        let mut raw = serde_json::to_value(&program).unwrap();
        raw["commands"][0]["target"] = "exec".into();
        assert!(serde_json::from_value::<NativeCommandProgram>(raw).is_err());
        let mut raw = serde_json::to_value(&program).unwrap();
        raw["commands"][0]["script"] = "not a command".into();
        assert!(serde_json::from_value::<NativeCommandProgram>(raw).is_err());
    }

    #[test]
    fn m29r_native_command_bank_deserialize_accepts_21_to_28_and_rejects_29_duplicates_and_invalid() {
        #[derive(Debug, Eq, PartialEq, Serialize, Deserialize)]
        struct BankHolder {
            #[serde(deserialize_with = "super::deserialize_bank")]
            commands: NativeCommandBank,
        }
        let make_program = |id: u32, activator: NativeActivator, subcommands: Vec<NativeTarget>| NativeCommandProgram {
            commands: vec![NativeCommand { id, target: NativeTarget::A, activator, subcommands }],
        };
        let all_sources: Vec<NativeSource> = NativeSource::all().collect();
        assert_eq!(all_sources.len(), NativeSource::COUNT);
        assert_eq!(NativeSource::COUNT, 28);

        // 21..=28 entries (including SinglePad* and LeftStickRing/RightStickRing) round-trip cleanly.
        for count in 21..=NativeSource::COUNT {
            let mut bank = NativeCommandBank::new();
            for (idx, &source) in all_sources.iter().take(count).enumerate() {
                let activator = match idx % 4 {
                    0 => NativeActivator::Press,
                    1 => NativeActivator::LongPress { hold_ms: 300 },
                    2 => NativeActivator::DoublePress { window_ms: 250 },
                    _ => NativeActivator::HoldRepeat { period_ms: 120 },
                };
                let subs = if source.is_stick_ring() || source.is_single_pad() {
                    vec![NativeTarget::B, NativeTarget::Lt]
                } else {
                    vec![]
                };
                bank.insert(source, make_program((idx + 1) as u32, activator, subs));
            }
            assert_eq!(bank.len(), count);
            let holder = BankHolder { commands: bank };
            let raw = serde_json::to_string(&holder).unwrap();
            let decoded: BankHolder = serde_json::from_str(&raw).unwrap();
            assert_eq!(decoded, holder);
        }

        // Dual-pad 20 ROWS + 2 stick rings (22 entries) round-trips cleanly.
        let mut rows_and_rings = NativeCommandBank::new();
        for (idx, source) in NativeSource::ROWS.into_iter().chain(NativeSource::RINGS).enumerate() {
            rows_and_rings.insert(
                source,
                make_program((idx + 1) as u32, NativeActivator::LongPress { hold_ms: 300 }, vec![NativeTarget::Y]),
            );
        }
        assert_eq!(rows_and_rings.len(), 22);
        let holder = BankHolder { commands: rows_and_rings };
        let raw = serde_json::to_string(&holder).unwrap();
        assert_eq!(serde_json::from_str::<BankHolder>(&raw).unwrap(), holder);

        let sample_prog = serde_json::to_string(&make_program(1, NativeActivator::Press, vec![])).unwrap();
        let all_entries: Vec<String> = all_sources
            .iter()
            .map(|&s| format!("{}:{}", serde_json::to_string(&s).unwrap(), sample_prog))
            .collect();

        // 29 items (all 28 + 29th valid key) must fail-closed at NativeSource::COUNT.
        let mut over_cap_dup = all_entries.clone();
        over_cap_dup.push(format!("{}:{}", serde_json::to_string(&NativeSource::LtFull).unwrap(), sample_prog));
        assert_eq!(over_cap_dup.len(), NativeSource::COUNT + 1);
        let raw_29_dup = format!(r#"{{"commands":{{{}}}}}"#, over_cap_dup.join(","));
        assert!(serde_json::from_str::<BankHolder>(&raw_29_dup).is_err());

        // 29 items (all 28 + 29th unknown key) must also fail-closed.
        let mut over_cap_unknown = all_entries;
        over_cap_unknown.push(format!(r#""extra_source":{sample_prog}"#));
        assert_eq!(over_cap_unknown.len(), NativeSource::COUNT + 1);
        let raw_29_unknown = format!(r#"{{"commands":{{{}}}}}"#, over_cap_unknown.join(","));
        assert!(serde_json::from_str::<BankHolder>(&raw_29_unknown).is_err());

        // Duplicate source key below cap must still fail-closed.
        let dup_small = format!(
            r#"{{"commands":{{{0}:{1},{0}:{1}}}}}"#,
            serde_json::to_string(&NativeSource::LeftStickRing).unwrap(),
            sample_prog,
        );
        assert!(serde_json::from_str::<BankHolder>(&dup_small).is_err());

        // Invalid program (!program.valid()) must still fail-closed.
        let invalid_prog = serde_json::to_string(&NativeCommandProgram { commands: vec![] }).unwrap();
        let invalid_raw = format!(
            r#"{{"commands":{{{}:{}}}}}"#,
            serde_json::to_string(&NativeSource::RightStickRing).unwrap(),
            invalid_prog,
        );
        assert!(serde_json::from_str::<BankHolder>(&invalid_raw).is_err());
    }
}
