//! Bounded ordinary native pad commands. No text, scripts, key injection,
//! executable commands, layouts or inherited VDF code enter this bank.
use super::{NativeSource, NativeTarget};
use serde::{Deserialize, Serialize, de::{self, MapAccess, Visitor}};
use std::{collections::BTreeMap, fmt};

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
                if bank.len() >= NativeSource::ROWS.len() || !program.valid() || bank.insert(source, program).is_some() {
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
}
