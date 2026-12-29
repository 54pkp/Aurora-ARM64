//! Ordered Steam controller documents and the legacy bindings shared by the
//! desktop editor and the game bridge.
use crate::{Obj, Value};
use std::collections::HashMap;

pub const MAX_BYTES: usize = 4 * 1024 * 1024;
pub const MAX_SETS: usize = 64;
pub const MAX_BINDINGS_PER_SET: usize = 256;
pub const MAX_BINDINGS: usize = 2048;
pub const MAX_ACTIONS: usize = 4096;
pub const MAX_ACTIONS_PER_INPUT: usize = 64;

#[derive(Debug, thiserror::Error)]
pub enum LayoutError {
    #[error(transparent)]
    Vdf(#[from] crate::Error),
    #[error("missing controller_mappings object")]
    MissingMappings,
    #[error("controller layout exceeds its size or binding limits")]
    Limit,
    #[error("invalid Aurora controller binding")]
    InvalidBinding,
}

#[derive(Debug, Clone, PartialEq)]
pub struct LayoutDocument(Obj);

#[derive(Default, Clone, Copy)]
struct Count {
    bindings: usize,
    actions: usize,
}

impl Count {
    fn add(&mut self, rhs: Self) {
        self.bindings += rhs.bindings;
        self.actions += rhs.actions;
    }

    fn check(self, max_bindings: usize) -> Result<(), LayoutError> {
        if self.bindings > max_bindings || self.actions > MAX_ACTIONS {
            return Err(LayoutError::Limit);
        }
        Ok(())
    }
}

/// Steam stores binding commands in ordered activators with duplicate keys.
pub fn commands(input: &Obj) -> impl Iterator<Item = &str> {
    input.obj("activators").into_iter().flat_map(Obj::iter).filter_map(|(_, act)| {
        act.as_obj()?.obj("bindings")
    }).flat_map(Obj::iter).filter_map(|(key, value)| {
        key.eq_ignore_ascii_case("binding").then(|| value.as_str()).flatten()
    })
}

fn lookup_localized<'a>(lang: &'a Obj, token: &str, raw: &str) -> Option<&'a str> {
    lang.str(token)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or_else(|| lang.str(raw).map(str::trim).filter(|s| !s.is_empty()))
}

impl LayoutDocument {
    pub fn parse(text: &str) -> Result<Self, LayoutError> {
        if text.len() > MAX_BYTES {
            return Err(LayoutError::Limit);
        }
        let root = crate::parse(text.strip_prefix('\u{feff}').unwrap_or(text))?;
        let mappings = root.obj("controller_mappings").ok_or(LayoutError::MissingMappings)?;
        let doc = Self(root.clone());
        doc.validate(mappings)?;
        // The canonical encoding must fit the same on-disk limit.
        if doc.write().len() > MAX_BYTES {
            return Err(LayoutError::Limit);
        }
        Ok(Self(root))
    }

    pub fn automatic() -> Self {
        Self(Obj::default().with_obj("controller_mappings", Obj::default()
            .with("version", "3").with("controller_type", "controller_xboxone")))
    }

    pub fn write(&self) -> String {
        crate::write(&self.0)
    }

    pub fn mappings(&self) -> &Obj {
        self.0.obj("controller_mappings").expect("validated layout root")
    }

    pub fn title(&self) -> Option<&str> {
        let raw = self.mappings().str("title").map(str::trim).filter(|title| !title.is_empty())?;
        if let Some(token) = raw.strip_prefix('#') {
            if token.trim().is_empty() { return None; }
            if let Some(loc) = self.mappings().obj("localization") {
                if let Some(val) = loc.obj("english").and_then(|lang| lookup_localized(lang, token, raw)) {
                    return Some(val);
                }
                for (_, lang_val) in loc.iter() {
                    if let Some(val) = lang_val.as_obj().and_then(|lang| lookup_localized(lang, token, raw)) {
                        return Some(val);
                    }
                }
            }
            return None;
        }
        Some(raw)
    }

    pub fn set_title(&mut self, title: &str) {
        let (_, Value::Obj(mappings)) = self
            .0
            .0
            .iter_mut()
            .find(|(k, v)| k.eq_ignore_ascii_case("controller_mappings") && v.as_obj().is_some())
            .unwrap()
        else {
            unreachable!()
        };
        let clean: String = title.chars().filter(|c| !c.is_control()).take(128).collect();
        mappings.0.retain(|(key, _)| !key.eq_ignore_ascii_case("title"));
        if !clean.trim().is_empty() {
            mappings.0.push(("title".into(), Value::Str(clean.trim().to_string())));
        }
    }

    pub fn clear_binding(&mut self, input: Control) {
        let (_, Value::Obj(mappings)) = self
            .0
            .0
            .iter_mut()
            .find(|(k, v)| k.eq_ignore_ascii_case("controller_mappings") && v.as_obj().is_some())
            .unwrap()
        else {
            unreachable!()
        };
        if let Some((_, Value::Obj(bindings))) = mappings.0.iter_mut().find(|(k, _)| k.eq_ignore_ascii_case("aurora_bindings")) {
            bindings.0.retain(|(key, _)| Control::named(key) != Some(input));
        }
    }

    /// A control that is referenced by an active native action in any preset
    /// must not be silently presented as a legacy-only editable binding.
    /// The document remains unchanged; ambiguous duplicate group IDs are
    /// conservatively checked rather than selecting an arbitrary group.
    pub fn has_native_control(&self, control: Control) -> bool {
        let (source, input_name) = control.steam();
        let m = self.mappings();
        m.iter().filter(|(key, _)| key.eq_ignore_ascii_case("preset"))
            .filter_map(|(_, v)| v.as_obj())
            .filter_map(|preset| preset.obj("group_source_bindings"))
            .flat_map(Obj::iter)
            .any(|(id, binding)| {
                let mut words = binding.as_str().unwrap_or_default().split_whitespace();
                if words.next() != Some(source) || words.next() != Some("active") {
                    return false;
                }
                m.iter().filter(|(key, _)| key.eq_ignore_ascii_case("group"))
                    .filter_map(|(_, v)| v.as_obj())
                    .filter(|group| group.str("id") == Some(id))
                    .any(|group| group.obj("gameactions").is_some()
                        || group.obj("inputs").into_iter().flat_map(Obj::iter)
                            .filter(|(name, _)| name.eq_ignore_ascii_case(input_name))
                            .filter_map(|(_, v)| v.as_obj())
                            .flat_map(commands)
                            .any(|command| matches!(Output::parse(command), Some(Output::Native(..)))))
            })
    }

    /// Collect all distinct `(action_set, action_name)` pairs defined or
    /// referenced by a native Steam Input document.
    pub fn native_actions(&self) -> Vec<(String, String)> {
        let mut out: Vec<(String, String)> = Vec::new();
        let m = self.mappings();
        for (_, value) in m.iter().filter(|(k, _)| k.eq_ignore_ascii_case("group")) {
            let Some(group) = value.as_obj() else { continue };
            for (_, raw) in group.obj("inputs").into_iter().flat_map(Obj::iter) {
                let Some(inp) = raw.as_obj() else { continue };
                for cmd in commands(inp) {
                    if let Some(Output::Native(set, act)) = Output::parse(cmd) {
                        if !out.iter().any(|(s, a)| s == &set && a == &act) {
                            out.push((set, act));
                        }
                    }
                }
            }
            if let Some(ga) = group.obj("gameactions") {
                for (set, act) in ga.iter() {
                    if let Some(act_name) = act.as_str() {
                        if !out.iter().any(|(s, a)| s == set && a == act_name) {
                            out.push((set.to_string(), act_name.to_string()));
                        }
                    }
                }
            }
        }
        out
    }

    fn validate(&self, m: &Obj) -> Result<(), LayoutError> {
        let mut groups = HashMap::new();
        let mut definitions = Count::default();
        let mut sets = 0;
        let mut references = 0;
        let mut expanded = Count::default();
        for (_, value) in m.iter().filter(|(k, _)| k.eq_ignore_ascii_case("group")) {
            let Some(group) = value.as_obj() else { continue };
            let mut count = Count::default();
            for (_, input) in group.obj("inputs").into_iter().flat_map(Obj::iter) {
                let actions = input.as_obj().map_or(0, |input| commands(input).count());
                if actions > MAX_ACTIONS_PER_INPUT {
                    return Err(LayoutError::Limit);
                }
                count.add(Count { bindings: 1, actions });
            }
            if let Some(analog) = group.obj("gameactions") {
                if analog.0.len() > MAX_ACTIONS_PER_INPUT {
                    return Err(LayoutError::Limit);
                }
                count.add(Count { bindings: 1, actions: analog.0.len() });
            }
            definitions.add(count);
            definitions.check(MAX_BINDINGS)?;
            if let Some(id) = group.str("id") {
                groups.insert(id, count);
            }
        }
        for (_, value) in m.iter().filter(|(k, _)| k.eq_ignore_ascii_case("preset")) {
            sets += 1;
            let mut count = Count::default();
            let mut seen = std::collections::HashSet::new();
            for (id, source) in value.as_obj().and_then(|p| p.obj("group_source_bindings")).into_iter().flat_map(Obj::iter) {
                references += 1;
                if references > MAX_BINDINGS {
                    return Err(LayoutError::Limit);
                }
                let mut words = source.as_str().unwrap_or_default().split_whitespace();
                if words.next().is_some() && words.next() == Some("active") {
                    if !seen.insert(id) {
                        return Err(LayoutError::InvalidBinding);
                    }
                    if let Some(group) = groups.get(id) {
                        count.add(*group);
                    }
                }
            }
            count.check(MAX_BINDINGS_PER_SET)?;
            expanded.add(count);
        }
        for key in ["actions", "action_layers"] {
            if m.obj(key).is_some_and(|sets| sets.0.len() > MAX_SETS) {
                return Err(LayoutError::Limit);
            }
        }
        let overrides = self.overrides().count();
        if sets > MAX_SETS || overrides > MAX_BINDINGS_PER_SET {
            return Err(LayoutError::Limit);
        }
        let overrides = Count { bindings: overrides, actions: overrides };
        definitions.add(overrides);
        expanded.add(overrides);
        definitions.check(MAX_BINDINGS)?;
        expanded.check(MAX_BINDINGS)
    }

    pub fn overrides(&self) -> impl Iterator<Item = (Control, Output)> + '_ {
        self.mappings().obj("aurora_bindings").into_iter().flat_map(Obj::iter).filter_map(|(name, value)| {
            Some((Control::named(name)?, Output::parse(value.as_str()?)?))
        })
    }

    pub fn set_binding(&mut self, input: Control, output: &Output) {
        let (_, Value::Obj(mappings)) = self.0.0.iter_mut().find(|(k, v)| k.eq_ignore_ascii_case("controller_mappings") && v.as_obj().is_some()).unwrap() else {
            unreachable!()
        };
        if mappings.obj("aurora_bindings").is_none() {
            mappings.0.retain(|(key, _)| !key.eq_ignore_ascii_case("aurora_bindings"));
            mappings.0.push(("aurora_bindings".into(), Value::Obj(Obj::default())));
        }
        let (_, Value::Obj(bindings)) = mappings.0.iter_mut().find(|(k, _)| k.eq_ignore_ascii_case("aurora_bindings")).unwrap() else {
            unreachable!()
        };
        bindings.0.retain(|(key, _)| Control::named(key) != Some(input));
        bindings.0.push((input.name().into(), Value::Str(output.encode())));
    }

    /// Compile simple Legacy groups from the startup base set. Aurora overrides
    /// apply last. Native Steam Input uses its own actions.
    pub fn legacy_map(&self) -> LegacyMap {
        self.legacy_map_for_set(None, &[]).unwrap_or_default()
    }

    /// Compile the named base set (or startup base) and explicitly active
    /// layers, in activation order. Later layers replace earlier groups for
    /// the same source. This is a read-only projection, not a VDF edit.
    pub fn legacy_map_for_set(&self, base: Option<&str>, layers: &[&str]) -> Option<LegacyMap> {
        let mut map = LegacyMap::default();
        let m = self.mappings();
        let groups: HashMap<_, _> = m.iter().filter(|(k, _)| k.eq_ignore_ascii_case("group"))
            .filter_map(|(_, v)| { let group = v.as_obj()?; Some((group.str("id")?, group)) }).collect();
        let presets = || m.iter().filter(|(k, _)| k.eq_ignore_ascii_case("preset")).filter_map(|(_, v)| v.as_obj());
        let is_layer = |name: &str| m.iter().any(|(key, value)|
            key.eq_ignore_ascii_case("action_layers")
                && value.as_obj().is_some_and(|defs| defs.get(name).is_some()));
        let named = |name: &str| {
            let mut matches = presets().filter(|p| p.str("name") == Some(name));
            let only = matches.next()?;
            matches.next().is_none().then_some(only)
        };
        let base_preset = if let Some(name) = base {
            if is_layer(name) { return None; }
            Some(named(name)?)
        } else {
            // Only a valid, unambiguous base set may override the startup
            // default. A layer isn't a base even if its id is 0 or it's first.
            let selected = self.custom_legacy_startup_set().filter(|wanted|
                self.editable_action_sets().is_ok_and(|sets| sets.iter().any(|(id, _)| id == *wanted)));
            let bases = || presets().filter(|p| !p.str("name").is_some_and(is_layer));
            selected.and_then(named)
                .or_else(|| bases().find(|p| p.str("id") == Some("0")))
                .or_else(|| bases().next())
        };

        let mut active = base_preset.map_or_else(Vec::new, |p| legacy_group_links(p, &groups));
        if base_preset.is_some() {
            for name in layers {
                let Some(layer) = is_layer(name).then(|| named(name)).flatten() else { continue };
                let links = legacy_group_links(layer, &groups);
                let sources: std::collections::HashSet<_> = links.iter().map(|(source, _)| *source).collect();
                active.retain(|(source, _)| !sources.contains(source));
                active.extend(links);
            }
        }
        for (source, group) in active {
            if let Some(control) = Control::from_steam(source, "") {
                let output = match group.str("mode") {
                    Some("absolute_mouse" | "relative_mouse" | "mouse_joystick") => Some(Output::MouseMove),
                    Some("joystick_move") if Control::stick(source).is_some() && group.obj("gameactions").is_none() => {
                        let swap = group.path(&["settings"]).and_then(|s| s.str("output_joystick")) == Some("1");
                        Some(Output::Pad(if swap { Control::RightStick } else { Control::LeftStick }))
                    }
                    _ => None,
                };
                if let Some(output) = output {
                    map.0.insert(control, vec![output]);
                }
            }
            for (name, raw) in group.obj("inputs").into_iter().flat_map(Obj::iter) {
                let Some(control) = Control::from_steam(source, name) else { continue };
                let Some(input) = raw.as_obj() else { continue };
                let outputs: Vec<_> = commands(input).filter_map(Output::parse)
                    .filter(|o| !matches!(o, Output::Native(..))).collect();
                if !outputs.is_empty() {
                    map.0.insert(control, outputs);
                }
            }
        }
        for (input, output) in self.overrides() {
            map.0.insert(input, vec![output]);
        }
        Some(map)
    }
}

fn legacy_group_links<'a>(preset: &'a Obj, groups: &HashMap<&'a str, &'a Obj>) -> Vec<(&'a str, &'a Obj)> {
    preset.obj("group_source_bindings").into_iter().flat_map(Obj::iter).filter_map(|(id, raw)| {
        let mut words = raw.as_str()?.split_whitespace();
        let source = words.next()?;
        if words.next() != Some("active") { return None; }
        Some((source, *groups.get(id)?))
    }).collect()
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LegacyMap(pub std::collections::BTreeMap<Control, Vec<Output>>);

macro_rules! controls {
    ($($id:ident => ($name:literal, $source:literal, $input:literal)),+ $(,)?) => {
        #[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
        pub enum Control { $($id),+ }
        impl Control {
            pub const ALL: &[Self] = &[$(Self::$id),+];
            pub fn name(self) -> &'static str {
                match self { $(Self::$id => $name),+ }
            }
            pub fn from_steam(source: &str, input: &str) -> Option<Self> {
                match (source, input) { $(($source, $input) => Some(Self::$id),)+ _ => None }
            }
            pub fn steam(self) -> (&'static str, &'static str) {
                match self { $(Self::$id => ($source, $input)),+ }
            }
        }
    };
}

controls! {
    A => ("A", "button_diamond", "button_a"),
    B => ("B", "button_diamond", "button_b"),
    X => ("X", "button_diamond", "button_x"),
    Y => ("Y", "button_diamond", "button_y"),
    LB => ("LB", "switch", "left_bumper"),
    RB => ("RB", "switch", "right_bumper"),
    LT => ("LT", "left_trigger", "edge"),
    RT => ("RT", "right_trigger", "edge"),
    L3 => ("L3", "left_joystick", "click"),
    R3 => ("R3", "right_joystick", "click"),
    Start => ("Start", "switch", "button_escape"),
    Back => ("Back", "switch", "button_menu"),
    Up => ("D-pad ↑", "dpad", "dpad_north"),
    Down => ("D-pad ↓", "dpad", "dpad_south"),
    Left => ("D-pad ←", "dpad", "dpad_west"),
    Right => ("D-pad →", "dpad", "dpad_east"),
    L4 => ("L4", "switch", "button_back_left"),
    R4 => ("R4", "switch", "button_back_right"),
    L5 => ("L5", "switch", "button_back_left2"),
    R5 => ("R5", "switch", "button_back_right2"),
    LeftStick => ("Left stick", "left_joystick", ""),
    RightStick => ("Right stick", "right_joystick", ""),
    LeftStickUp => ("LS ↑", "left_joystick", "dpad_north"),
    LeftStickDown => ("LS ↓", "left_joystick", "dpad_south"),
    LeftStickLeft => ("LS ←", "left_joystick", "dpad_west"),
    LeftStickRight => ("LS →", "left_joystick", "dpad_east"),
    RightStickUp => ("RS ↑", "right_joystick", "dpad_north"),
    RightStickDown => ("RS ↓", "right_joystick", "dpad_south"),
    RightStickLeft => ("RS ←", "right_joystick", "dpad_west"),
    RightStickRight => ("RS →", "right_joystick", "dpad_east"),
    Gyro => ("Gyroscope", "gyro", ""),
}

impl Control {
    pub fn named(name: &str) -> Option<Self> {
        Self::ALL.iter().copied().find(|c| c.name().eq_ignore_ascii_case(name)).or_else(|| match name.to_ascii_uppercase().as_str() {
            "LEFT_BUMPER" => Some(Self::LB), "RIGHT_BUMPER" => Some(Self::RB),
            "LEFT_TRIGGER" => Some(Self::LT), "RIGHT_TRIGGER" => Some(Self::RT),
            "LEFT_STICK" => Some(Self::L3), "RIGHT_STICK" => Some(Self::R3),
            "DPAD_UP" => Some(Self::Up), "DPAD_DOWN" => Some(Self::Down),
            "DPAD_LEFT" => Some(Self::Left), "DPAD_RIGHT" => Some(Self::Right),
            _ => None,
        })
    }

    fn stick(source: &str) -> Option<Self> {
        Self::from_steam(source, "").filter(|c| matches!(c, Self::LeftStick | Self::RightStick))
    }

    pub fn button(self) -> u16 {
        match self {
            Self::A => 0x1000, Self::B => 0x2000, Self::X => 0x4000, Self::Y => 0x8000,
            Self::LB => 0x0100, Self::RB => 0x0200, Self::L3 => 0x0040, Self::R3 => 0x0080,
            Self::Start => 0x0010, Self::Back => 0x0020, Self::Up => 1, Self::Down => 2,
            Self::Left => 4, Self::Right => 8, _ => 0,
        }
    }

    pub fn pad_output(self) -> bool {
        self.button() != 0 || matches!(self, Self::LT | Self::RT | Self::LeftStick | Self::RightStick)
    }

    pub fn vector(self) -> bool {
        matches!(self, Self::LeftStick | Self::RightStick | Self::Gyro)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub enum Output {
    Unassigned,
    Pad(Control),
    Key(u16),
    MouseButton(u8),
    Wheel(i8),
    MouseMove,
    Native(String, String),
}

impl Output {
    pub fn parse(command: &str) -> Option<Self> {
        let raw = command.split(',').next()?.trim();
        let mut words = raw.splitn(2, char::is_whitespace);
        let kind = words.next()?;
        let value = words.next().unwrap_or_default().trim();
        match kind.to_ascii_lowercase().as_str() {
            "unassigned" if value.is_empty() => Some(Self::Unassigned),
            "pad" | "xinput_button" | "gamepad_button" => {
                let control = Control::named(value)?;
                control.pad_output().then_some(Self::Pad(control))
            }
            "key_press" => key_code(value).map(Self::Key),
            "mouse_button" => match value.to_ascii_uppercase().as_str() {
                "LEFT" | "1" => Some(Self::MouseButton(1)),
                "RIGHT" | "2" => Some(Self::MouseButton(2)),
                "MIDDLE" | "3" => Some(Self::MouseButton(3)),
                "4" => Some(Self::MouseButton(4)),
                "5" => Some(Self::MouseButton(5)),
                "WHEEL_UP" => Some(Self::Wheel(1)),
                "WHEEL_DOWN" => Some(Self::Wheel(-1)),
                _ => None,
            },
            "mouse_move" if value.is_empty() => Some(Self::MouseMove),
            "game_action" => {
                let mut names = value.split_whitespace();
                Some(Self::Native(names.next()?.into(), names.next()?.into()))
            }
            _ => None,
        }
    }

    pub fn encode(&self) -> String {
        match self {
            Self::Unassigned => "unassigned".into(),
            Self::Pad(c) => format!("pad {}", c.name()),
            Self::Key(k) => format!("key_press VK_{k:02X}"),
            Self::MouseButton(b) => format!("mouse_button {b}"),
            Self::Wheel(n) => format!("mouse_button WHEEL_{}", if *n > 0 { "UP" } else { "DOWN" }),
            Self::MouseMove => "mouse_move".into(),
            Self::Native(set, action) => format!("game_action {set} {action}"),
        }
    }

    pub fn display_label(&self) -> String {
        match self {
            Self::Unassigned => "Unassigned".into(),
            Self::Pad(c) => format!("Pad: {}", c.name()),
            Self::Key(k) => format!("Key: {}", key_name(*k)),
            Self::MouseButton(1) => "Mouse: Left".into(),
            Self::MouseButton(2) => "Mouse: Right".into(),
            Self::MouseButton(3) => "Mouse: Middle".into(),
            Self::MouseButton(n) => format!("Mouse: Button {n}"),
            Self::Wheel(n) if *n > 0 => "Mouse: Wheel Up".into(),
            Self::Wheel(_) => "Mouse: Wheel Down".into(),
            Self::MouseMove => "Relative Mouse".into(),
            Self::Native(set, action) => format!("{set} · {action}"),
        }
    }
}

pub fn key_name(vk: u16) -> String {
    match vk {
        0x08 => "Backspace".into(),
        0x09 => "Tab".into(),
        0x0d => "Enter".into(),
        0x10 => "Shift".into(),
        0x11 => "Ctrl".into(),
        0x12 => "Alt".into(),
        0x1b => "Esc".into(),
        0x20 => "Space".into(),
        0x21 => "Page Up".into(),
        0x22 => "Page Down".into(),
        0x23 => "End".into(),
        0x24 => "Home".into(),
        0x25 => "Left".into(),
        0x26 => "Up".into(),
        0x27 => "Right".into(),
        0x28 => "Down".into(),
        0x2d => "Insert".into(),
        0x2e => "Delete".into(),
        0x30..=0x39 | 0x41..=0x5a => (vk as u8 as char).to_string(),
        0x70..=0x87 => format!("F{}", vk - 0x6f),
        0xba => ";".into(),
        0xbb => "=".into(),
        0xbc => ",".into(),
        0xbd => "-".into(),
        0xbe => ".".into(),
        0xbf => "/".into(),
        0xc0 => "`".into(),
        0xdb => "[".into(),
        0xdc => "\\".into(),
        0xdd => "]".into(),
        0xde => "'".into(),
        _ => format!("VK_{vk:02X}"),
    }
}

pub fn key_code(key: &str) -> Option<u16> {
    let uppercase = key.to_ascii_uppercase();
    let name = uppercase.trim_start_matches("KEY_");
    let code = match name.as_bytes() {
        [c] if c.is_ascii_alphanumeric() => u16::from(*c),
        _ => match name {
            "BACKSPACE" => 0x08, "TAB" => 0x09, "ENTER" | "RETURN" => 0x0d,
            "SHIFT" | "LSHIFT" => 0x10, "CTRL" | "LCTRL" | "CONTROL" => 0x11,
            "ALT" | "LALT" => 0x12, "ESC" | "ESCAPE" => 0x1b, "SPACE" => 0x20,
            "PAGEUP" | "PGUP" => 0x21, "PAGEDOWN" | "PGDN" => 0x22,
            "END" => 0x23, "HOME" => 0x24,
            "LEFT" => 0x25, "UP" => 0x26, "RIGHT" => 0x27, "DOWN" => 0x28,
            "INSERT" => 0x2d, "DELETE" => 0x2e,
            "SEMICOLON" => 0xba, "EQUAL" | "EQUALS" => 0xbb, "COMMA" => 0xbc,
            "MINUS" => 0xbd, "PERIOD" => 0xbe, "SLASH" => 0xbf, "BACKQUOTE" => 0xc0,
            "LEFTBRACKET" => 0xdb, "BACKSLASH" => 0xdc, "RIGHTBRACKET" => 0xdd,
            "APOSTROPHE" => 0xde,
            _ if name.starts_with("F") => 0x6f + name[1..].parse::<u16>().ok().filter(|f| (1..=24).contains(f))?,
            _ => u16::from_str_radix(name.strip_prefix("VK_")?, 16).ok()?,
        },
    };
    (matches!(code, 0x08 | 0x09 | 0x0d | 0x10..=0x12 | 0x1b | 0x20..=0x28 | 0x2d..=0x2e | 0x30..=0x39 | 0x41..=0x5a | 0x60..=0x87 | 0xba..=0xc0 | 0xdb..=0xde)).then_some(code)
}

#[cfg(test)]
mod w27_controller_tests {
    use super::*;
    use Control::*;

    #[test]
    fn independent_shoulder_overrides_and_four_directions_round_trip() {
        let mut doc = LayoutDocument::automatic();
        for (source, target) in [(Up, Down), (Down, Up), (Left, Right), (Right, Left),
            (LB, A), (RB, B)] {
            doc.set_binding(source, &Output::Pad(target));
        }
        let initial = doc.legacy_map();
        assert_eq!(initial.0.len(), 6);
        let readback = LayoutDocument::parse(&doc.write()).unwrap();
        assert_eq!(readback, doc);
        assert_eq!(readback.legacy_map(), initial);
        let mut edited = readback.clone();
        edited.clear_binding(LB);
        assert!(!edited.legacy_map().0.contains_key(&LB));
        for direction in [RB, Up, Down, Left, Right] {
            assert_eq!(edited.legacy_map().0.get(&direction), initial.0.get(&direction));
        }
        let mut edited = readback.clone();
        edited.set_binding(RB, &Output::Pad(Y));
        assert_eq!(edited.legacy_map().0.get(&LB), initial.0.get(&LB));
        for direction in [Up, Down, Left, Right] {
            assert_eq!(edited.legacy_map().0.get(&direction), initial.0.get(&direction));
        }
        assert_eq!(LayoutDocument::parse(&edited.write()).unwrap(), edited);
    }

    #[test]
    fn imported_alias_edit_and_clear_affect_only_the_requested_digital_control() {
        let mut doc = LayoutDocument::parse(r#""controller_mappings" {
            "aurora_bindings" {
                "LEFT_BUMPER" "pad A" "RIGHT_BUMPER" "pad B"
                "DPAD_UP" "pad DPAD_DOWN" "unknown" "preserve"
            }
        }"#).unwrap();
        doc.set_binding(LB, &Output::Pad(Y));
        assert_eq!(doc.overrides().filter(|(key, _)| *key == LB).count(), 1);
        assert_eq!(doc.legacy_map().0.get(&RB), Some(&vec![Output::Pad(B)]));
        // Existing aliases and unknown fields survive edits to other controls.
        assert!(doc.mappings().obj("aurora_bindings").unwrap().str("unknown").is_some());
        doc.clear_binding(RB);
        assert!(!doc.legacy_map().0.contains_key(&RB));
        assert_eq!(doc.legacy_map().0.get(&LB), Some(&vec![Output::Pad(Y)]));
        assert_eq!(doc.mappings().obj("aurora_bindings").unwrap().str("DPAD_UP"), Some("pad DPAD_DOWN"));
        assert_eq!(LayoutDocument::parse(&doc.write()).unwrap(), doc);
    }

    #[test]
    fn native_shoulder_is_detected_without_marking_opposite_shoulder_or_changing_actions() {
        let source = r#""controller_mappings"
        {
            "group" { "id" "1" "mode" "switches"
                "inputs" {
                    "left_bumper" { "activators" { "full_press" { "bindings" { "binding" "game_action game jump" } } } }
                    "right_bumper" { "activators" { "full_press" { "bindings" { "binding" "gamepad_button RIGHT_BUMPER" } } } }
                }
            }
            "preset" { "id" "0" "group_source_bindings" { "1" "switch active" } }
        }"#;
        let mut doc = LayoutDocument::parse(source).unwrap();
        assert!(doc.has_native_control(LB));
        assert!(!doc.has_native_control(RB));
        assert!(!doc.has_native_control(Up));
        let native_actions = doc.native_actions();
        assert!(!native_actions.is_empty());
        doc.set_binding(RB, &Output::Pad(Y));
        let parsed = LayoutDocument::parse(&doc.write()).unwrap();
        assert!(parsed.has_native_control(LB));
        assert_eq!(parsed.native_actions(), native_actions);
        assert_eq!(parsed.legacy_map().0.get(&RB), Some(&vec![Output::Pad(Y)]));
    }
}


// Private-copy action-set editing. Steam's preset name is a machine key:
// native bindings, layer references and action definitions can refer to it.
const LEGACY_STARTUP_SET: &str = "aurora_legacy_startup_set";
type SetEditResult<T> = Result<T, &'static str>;

fn set_value<'a>(o: &'a Obj, k: &str) -> SetEditResult<Option<&'a Value>> {
    let mut hits = o.iter().filter(|(key, _)| key.eq_ignore_ascii_case(k));
    let value = hits.next().map(|(_, v)| v);
    if hits.next().is_some() { Err("ambiguous layout field") } else { Ok(value) }
}
fn set_obj<'a>(o: &'a Obj, k: &str) -> SetEditResult<Option<&'a Obj>> {
    set_value(o, k)?.map(|v| v.as_obj().ok_or("expected a layout object")).transpose()
}
fn set_str<'a>(o: &'a Obj, k: &str) -> SetEditResult<Option<&'a str>> {
    set_value(o, k)?.map(|v| v.as_str().ok_or("expected layout text")).transpose()
}
fn set_title_valid(s: &str) -> bool {
    !s.is_empty() && s.trim() == s && !s.starts_with('#') && !s.chars().any(char::is_control)
        && s.chars().count() <= 128
}
fn set_key_valid(s: &str) -> bool {
    !s.is_empty() && s.trim() == s && !s.chars().any(char::is_control) && s.len() <= 256
}
fn edit_obj<'a>(o: &'a mut Obj, k: &str) -> SetEditResult<&'a mut Obj> {
    let pos = if let Some(pos) = o.0.iter().position(|(key, _)| key.eq_ignore_ascii_case(k)) {
        pos
    } else {
        o.0.push((k.into(), Value::Obj(Obj::default())));
        o.0.len()-1
    };
    match &mut o.0[pos].1 { Value::Obj(value) => Ok(value), _ => Err("expected a layout object") }
}
fn edit_text(o: &mut Obj, k: &str, s: &str) {
    if let Some((_, value)) = o.0.iter_mut().find(|(key, _)| key.eq_ignore_ascii_case(k)) {
        *value = Value::Str(s.into());
    } else { o.0.push((k.into(), Value::Str(s.into()))); }
}

impl LayoutDocument {
    /// Base sets only, in preset order. The first string is an immutable key,
    /// not a row index or editable caption. Ambiguous documents are read-only.
    pub fn editable_action_sets(&self) -> Result<Vec<(String, String)>, &'static str> {
        use std::collections::HashSet;
        let m = set_obj(&self.0,"controller_mappings")?.ok_or("missing layout")?;
        let defs = set_obj(m,"actions")?;
        let layers = set_obj(m,"action_layers")?;
        let mut defined = HashSet::new();
        for obj in [defs, layers].into_iter().flatten() {
            for (key, def) in obj.iter() {
                if !set_key_valid(key) || !defined.insert(key.to_ascii_lowercase()) {
                    return Err("ambiguous action-set or layer definition");
                }
                set_str(def.as_obj().ok_or("invalid action-set definition")?,"title")?;
            }
        }
        // The existing display summarizer reads canonical preset keys and
        // case-sensitive action/layer names. Do not edit an imported alias it
        // would display differently after reopening.
        if m.iter().any(|(k,_)| k.eq_ignore_ascii_case("preset") && k!="preset") {
            return Err("unsupported preset field spelling");
        }
        let mut keys = HashSet::new();
        let mut ids = HashSet::new();
        let mut out = Vec::new();
        for (_, v) in m.iter().filter(|(k,_)| k.eq_ignore_ascii_case("preset")) {
            let preset = v.as_obj().ok_or("invalid preset")?;
            let key = set_str(preset,"name")?.ok_or("preset has no stable name")?;
            if !set_key_valid(key) || !keys.insert(key.to_ascii_lowercase()) {
                return Err("ambiguous preset name");
            }
            if let Some(raw) = set_str(preset,"id")? {
                let id = raw.parse::<u32>().map_err(|_| "invalid preset id")?;
                if id.to_string()!=raw || !ids.insert(id) { return Err("ambiguous preset id"); }
            }
            if [defs,layers].into_iter().flatten().any(|obj| obj.iter().any(|(k,_)|k!=key && k.eq_ignore_ascii_case(key))) {
                return Err("mismatched preset definition spelling");
            }
            if layers.is_some_and(|l| l.get(key).is_some()) { continue; }
            let title = match defs.and_then(|d| d.get(key)) {
                Some(v) => set_str(v.as_obj().ok_or("invalid set definition")?,"title")?.unwrap_or(key),
                None => key,
            };
            out.push((key.to_string(), title.to_string()));
        }
        if set_str(m,LEGACY_STARTUP_SET)?.is_some_and(|key| !out.iter().any(|(id,_)| id==key)) {
            return Err("unknown layout startup set");
        }
        Ok(out)
    }

    fn with_set_edit<T>(&mut self, f: impl FnOnce(&mut Obj) -> SetEditResult<T>) -> SetEditResult<T> {
        let mut draft = self.clone();
        let val = f(edit_obj(&mut draft.0,"controller_mappings")?)?;
        draft.editable_action_sets()?;
        let checked = Self::parse(&draft.write()).map_err(|_| "edited layout exceeds limits or cannot be read back")?;
        if checked != draft { return Err("layout does not round trip"); }
        *self = checked;
        Ok(val)
    }

    /// Add an empty independent preset, never a duplicate of another set's bindings.
    pub fn add_action_set(&mut self, title: &str) -> Result<String, &'static str> {
        let rows = self.editable_action_sets()?;
        if !set_title_valid(title) || rows.iter().any(|(_, t)| t.eq_ignore_ascii_case(title)) {
            return Err("invalid or duplicate action-set title");
        }
        self.with_set_edit(|m| {
            let presets: Vec<_> = m.iter().filter(|(k,_)|k.eq_ignore_ascii_case("preset"))
                .filter_map(|(_,v)|v.as_obj()).collect();
            if presets.len() >= MAX_SETS { return Err("too many presets"); }
            // Original layouts without numeric IDs choose their first preset as
            // the legacy default. Never take id 0 away from that implicit default.
            let start = if presets.is_empty() { 0 } else { 1 };
            let id = (start..=MAX_SETS+1).find(|n| !presets.iter().any(|p| p.u64("id")==Some(*n as u64)))
                .ok_or("no free preset id")?;
            let name = (1..=3*MAX_SETS+1).map(|n|format!("AuroraSet_{n}")).find(|s|
                !presets.iter().any(|p|p.str("name").is_some_and(|n|n.eq_ignore_ascii_case(s)))
                    && !["actions","action_layers"].iter().any(|k|m.obj(k).is_some_and(|o|o.get(s).is_some()))
                    // Do not resurrect a deleted target by recycling its generated key.
                    && !m.obj(CURSOR_OPTIONS).is_some_and(|opts| [CursorVisibility::Visible, CursorVisibility::Hidden]
                        .iter().any(|side| opts.str(side.field()).is_some_and(|old| old.eq_ignore_ascii_case(s))))
            ).ok_or("no free action-set key")?;
            let defs = edit_obj(m,"actions")?;
            defs.0.push((name.clone(),Value::Obj(Obj::default().with("title",title))));
            m.0.push(("preset".into(),Value::Obj(Obj::default().with("id",id.to_string())
                .with("name",name.as_str()).with_obj("group_source_bindings",Obj::default()))));
            Ok(name)
        })
    }

    /// Edit only the caption. Numeric IDs, stable keys, layers, groups and
    /// unknown fields keep their original identities and relative order.
    pub fn rename_action_set(&mut self, key: &str, title: &str) -> Result<(), &'static str> {
        let rows = self.editable_action_sets()?;
        if !rows.iter().any(|(id,_)|id==key) { return Err("unknown base action set"); }
        if !set_title_valid(title) || rows.iter().any(|(id,t)|id!=key && t.eq_ignore_ascii_case(title)) {
            return Err("invalid or duplicate action-set title");
        }
        if rows.iter().any(|(id,t)|id==key && t==title) { return Ok(()); }
        self.with_set_edit(|m| {
            let def = edit_obj(edit_obj(m,"actions")?,key)?;
            edit_text(def,"title",title);
            Ok(())
        })
    }

    /// Aurora-only per-document option; not a system/global Steam setting
    /// and not a running game's active-set preference.
    pub fn custom_legacy_startup_set(&self) -> Option<&str> { self.mappings().str(LEGACY_STARTUP_SET) }
    pub fn set_legacy_startup_set(&mut self, key: Option<&str>) -> Result<(), &'static str> {
        let rows = self.editable_action_sets()?;
        if key.is_some_and(|k| !rows.iter().any(|(id,_)| id==k)) { return Err("unknown base action set"); }
        if self.custom_legacy_startup_set()==key { return Ok(()); }
        self.with_set_edit(|m| {
            if let Some(key) = key { edit_text(m,LEGACY_STARTUP_SET,key); }
            else { m.0.retain(|(k,_)| !k.eq_ignore_ascii_case(LEGACY_STARTUP_SET)); }
            Ok(())
        })
    }
}



/// Stable base-preset keys in this local document. Not the legacy startup
/// selection, a Steam account setting, or evidence of a live controller switch.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CursorActionSets {
    pub visible: Option<String>,
    pub hidden: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CursorVisibility {
    Visible,
    Hidden,
}
impl CursorVisibility {
    fn field(self) -> &'static str {
        match self {
            Self::Visible => "cursor_visible_action_set_key",
            Self::Hidden => "cursor_hidden_action_set_key",
        }
    }
}

impl CursorActionSets {
    pub fn target(&self, visibility: CursorVisibility) -> Option<&str> {
        match visibility {
            CursorVisibility::Visible => self.visible.as_deref(),
            CursorVisibility::Hidden => self.hidden.as_deref(),
        }
    }
}

const CURSOR_OPTIONS: &str = "misc_action_set_settings";

impl LayoutDocument {
    /// Re-resolve against the current base sets. A removed target is inactive,
    /// never mapped by title, preset position, layer name or default fallback.
    /// Structurally ambiguous documents are rejected rather than normalized.
    pub fn cursor_action_sets(&self) -> SetEditResult<CursorActionSets> {
        let rows = self.editable_action_sets()?;
        let Some(settings) = set_obj(self.mappings(), CURSOR_OPTIONS)? else {
            return Ok(CursorActionSets::default());
        };
        let read = |side: CursorVisibility| -> SetEditResult<Option<String>> {
            Ok(set_str(settings, side.field())?
                .filter(|key| rows.iter().any(|(name, _)| name == *key))
                .map(str::to_owned))
        };
        Ok(CursorActionSets {
            visible: read(CursorVisibility::Visible)?,
            hidden: read(CursorVisibility::Hidden)?,
        })
    }

    /// Update one option only. None clears just its key. Preserve the sibling
    /// (including an imported orphan), unrelated/duplicate vendor fields and
    /// their order. Missing options in legacy documents require no migration.
    pub fn set_cursor_action_set(
        &mut self,
        side: CursorVisibility,
        key: Option<&str>,
    ) -> SetEditResult<()> {
        self.cursor_action_sets()?; // reject duplicate or ill-typed fields on either side
        if let Some(key) = key {
            if !self.editable_action_sets()?.iter().any(|(name, _)| name == key) {
                return Err("unknown base action set");
            }
        }
        let field = side.field();
        let m = self.mappings();
        let existing = set_obj(m, CURSOR_OPTIONS)?
            .map(|settings| set_str(settings, field)).transpose()?.flatten();
        if existing == key || (key.is_none() && existing == Some("")) { return Ok(()); }
        self.with_set_edit(|m| {
            let settings = edit_obj(m, CURSOR_OPTIONS)?;
            if let Some(key) = key {
                edit_text(settings, field, key);
            } else {
                settings.0.retain(|(name, _)| !name.eq_ignore_ascii_case(field));
                if settings.0.is_empty() {
                    m.0.retain(|(name, _)| !name.eq_ignore_ascii_case(CURSOR_OPTIONS));
                }
            }
            Ok(())
        })
    }
}


#[cfg(test)]
mod w52_cursor_action_set_tests {
    use super::*;
    use CursorVisibility::{Hidden, Visible};

    // All documents in these tests are built in memory, never read from Steam.
    const A: &str = r#""preset" { "id" "10" "name" "A" "vendor" "1" "vendor" "2" }"#;
    const B: &str = r#""preset" { "id" "11" "name" "B" }"#;
    fn fixture(presets: &[&str], options: &str) -> LayoutDocument {
        let text = format!(r#""controller_mappings" {{
            "actions" {{ "A" {{ "title" "Same label" }} "B" {{ "title" "Same label" }} }}
            "action_layers" {{ "Layer" {{ "title" "Overlay" }} }}
            "preset" {{ "id" "22" "name" "Layer" }}
            {} {} "ext" "a" "ext" "b" }} "top_extension" {{ "x" "1" "x" "2" }}"#,
            presets.join(" "), options);
        LayoutDocument::parse(&text).unwrap()
    }

    #[test]
    fn w52_cursor_sides_round_trip_without_touching_startup_or_vendor_data() {
        let original = fixture(&[A,B],
            r#""aurora_legacy_startup_set" "B" "misc_action_set_settings" { "vendor" "left" "vendor" "right" }"#);
        let mut d = original.clone();
        let legacy = d.legacy_map();
        assert_eq!(d.cursor_action_sets().unwrap(), CursorActionSets::default());
        d.set_cursor_action_set(Visible, Some("A")).unwrap();
        assert_eq!(d.cursor_action_sets().unwrap().hidden, None);
        d.set_cursor_action_set(Hidden, Some("B")).unwrap();
        d = LayoutDocument::parse(&d.write()).unwrap();
        assert_eq!(d.cursor_action_sets().unwrap().target(Visible), Some("A"));
        assert_eq!(d.cursor_action_sets().unwrap().target(Hidden), Some("B"));
        assert_eq!(d.custom_legacy_startup_set(),Some("B"));
        assert_eq!(d.legacy_map(), legacy);
        let unchanged = d.write();
        for invalid in ["Same label", "0", "a", "Layer", "Missing", ""] {
            assert!(d.set_cursor_action_set(Visible, Some(invalid)).is_err());
            assert_eq!(d.write(),unchanged);
        }
        d.set_cursor_action_set(Visible, Some("B")).unwrap(); // both may select the same set
        d.set_cursor_action_set(Hidden, None).unwrap();
        assert_eq!(d.cursor_action_sets().unwrap().target(Visible), Some("B"));
        d.set_cursor_action_set(Visible, None).unwrap();
        assert_eq!(d,original); // all unknown ordered fields including duplicates restored
    }

    #[test]
    fn w52_cursor_reorder_rename_delete_and_id_reuse_never_use_caption_or_index() {
        let stored = r#""misc_action_set_settings" { "cursor_visible_action_set_key" "A" "cursor_hidden_action_set_key" "B" }"#;
        let mut reordered = fixture(&[B,A], stored);
        reordered.rename_action_set("A","Renamed").unwrap();
        assert_eq!(reordered.cursor_action_sets().unwrap().target(Visible),Some("A"));
        assert_eq!(reordered.cursor_action_sets().unwrap(),fixture(&[A,B],stored).cursor_action_sets().unwrap());
        // Definition and equal caption survive, another preset even takes its numeric id.
        let mut gone = fixture(&[B, r#""preset" { "id" "10" "name" "Replacement" }"#], stored);
        assert_eq!(gone.cursor_action_sets().unwrap(),CursorActionSets{visible:None,hidden:Some("B".into())});
        gone.set_cursor_action_set(Hidden, Some("Replacement")).unwrap();
        assert_eq!(gone.mappings().obj(CURSOR_OPTIONS).unwrap().str(Visible.field()),Some("A"));
        gone.set_cursor_action_set(Visible,None).unwrap();
        assert_eq!(gone.cursor_action_sets().unwrap().target(Hidden),Some("Replacement"));
        let mut orphan = fixture(&[B],r#""misc_action_set_settings" { "cursor_visible_action_set_key" "AuroraSet_1" }"#);
        assert_ne!(orphan.add_action_set("New role").unwrap(),"AuroraSet_1");
        assert_eq!(orphan.cursor_action_sets().unwrap().visible,None);
    }

    #[test]
    fn w52_cursor_legacy_empty_and_ambiguous_documents_fail_without_mutation() {
        let mut old = LayoutDocument::parse(r#""controller_mappings" { "preset" { "name" "Legacy" } }"#).unwrap();
        let baseline = old.clone();
        old.set_cursor_action_set(Visible,None).unwrap();
        assert_eq!(old,baseline);
        old.set_cursor_action_set(Visible,Some("Legacy")).unwrap();
        old.set_cursor_action_set(Visible,None).unwrap();
        assert_eq!(old,baseline); // last created option leaves no empty scaffolding
        let mut empty = fixture(&[],r#""misc_action_set_settings" { "cursor_hidden_action_set_key" "" }"#);
        let exact = empty.clone();
        assert_eq!(empty.cursor_action_sets().unwrap(),CursorActionSets::default());
        empty.set_cursor_action_set(Hidden,None).unwrap();
        assert_eq!(empty,exact);
        assert!(empty.set_cursor_action_set(Hidden,Some("A")).is_err());
        for mut bad in [
            fixture(&[A,r#""preset" { "id" "10" "name" "Other" }"#],""),
            fixture(&[A,r#""preset" { "id" "11" "name" "a" }"#],""),
            fixture(&[A],r#""misc_action_set_settings" {} "MISC_ACTION_SET_SETTINGS" {}"#),
            fixture(&[A],r#""misc_action_set_settings" "legacy scalar""#),
            fixture(&[A],r#""misc_action_set_settings" { "cursor_visible_action_set_key" "A" "CURSOR_VISIBLE_ACTION_SET_KEY" "A" }"#),
            fixture(&[A],r#""misc_action_set_settings" { "cursor_hidden_action_set_key" {} }"#),
        ] {
            let bytes = bad.write();
            assert!(bad.cursor_action_sets().is_err());
            assert!(bad.set_cursor_action_set(Visible,Some("A")).is_err());
            assert_eq!(bad.write(),bytes);
        }
    }
}

#[cfg(test)]
mod w42_action_set_edit_tests {
    use super::*;

    const SOURCE: &str = r#""controller_mappings" {
        "actions" { "Default" { "title" "Default" "unchanged" "d" } }
        "action_layers" { "Layer" { "title" "Aux" } }
        "group" { "id" "3" "mode" "four_buttons" "inputs" { "button_a" {
            "activators" { "Full_Press" { "bindings" { "binding" "xinput_button Y" } } }
        } } }
        "preset" { "id" "0" "name" "Default" "group_source_bindings" { "3" "button_diamond active" } }
        "preset" { "id" "2" "name" "Layer" "unknown" "x" "unknown" "y" }
        "vendor" { "field" "1" "field" "2" }
    }"#;

    #[test]
    fn w42_private_set_stable_key_layers_unknown_fields_and_global_legacy_map() {
        let mut doc = LayoutDocument::parse(SOURCE).unwrap();
        let original = doc.clone();
        assert_eq!(doc.editable_action_sets().unwrap(), vec![("Default".to_owned(),"Default".to_owned())]);
        let key = doc.add_action_set("Vehicle").unwrap();
        assert_ne!(key,"Vehicle");
        let mut doc = LayoutDocument::parse(&doc.write()).unwrap();
        doc.rename_action_set(&key,"Drive").unwrap();
        doc.rename_action_set("Default","Home").unwrap();
        let rows = doc.editable_action_sets().unwrap();
        assert_eq!(rows,vec![("Default".to_owned(),"Home".to_owned()),(key.clone(),"Drive".to_owned())]);
        let presets = |d: &LayoutDocument| d.mappings().iter().filter(|(k,_)|*k=="preset")
            .map(|(_,v)|v.clone()).collect::<Vec<_>>();
        assert_eq!(&presets(&doc)[..2],presets(&original).as_slice());
        assert_eq!(doc.mappings().get("group"),original.mappings().get("group"));
        assert_eq!(doc.mappings().get("action_layers"),original.mappings().get("action_layers"));
        assert_eq!(doc.mappings().get("vendor"),original.mappings().get("vendor"));
        assert_eq!(doc.mappings().path(&["actions","Default"]).unwrap().str("unchanged"),Some("d"));
        let legacy = original.legacy_map();
        assert_eq!(legacy.0.get(&Control::A),Some(&vec![Output::Pad(Control::Y)]));
        assert_eq!(doc.legacy_map(),legacy);
        doc.set_legacy_startup_set(Some(&key)).unwrap();
        let mut after = LayoutDocument::parse(&doc.write()).unwrap();
        assert_eq!(after.custom_legacy_startup_set(),Some(key.as_str()));
        assert!(after.legacy_map().0.is_empty());
        // Layout-scoped only: another document still compiles the default.
        assert_eq!(original.legacy_map(),legacy);
        after.set_legacy_startup_set(None).unwrap();
        assert_eq!(after.legacy_map(),legacy);
    }

    #[test]
    fn w52_legacy_explicit_layers_never_become_startup_and_vdf_round_trips() {
        use Control::*;
        let source = r#""controller_mappings" {
            "action_layers" { "Overlay" { "title" "Aux" "unknown" "a" "unknown" "b" } }
            "preset" { "id" "0" "name" "Overlay" "group_source_bindings" { "3" "button_diamond active" } }
            "preset" { "id" "1" "name" "Walk" "group_source_bindings" { "1" "button_diamond active" } }
            "preset" { "id" "2" "name" "Drive" "group_source_bindings" { "2" "button_diamond active" } }
            "group" { "id" "1" "inputs" { "button_a" { "activators" { "Full_Press" { "bindings" { "binding" "xinput_button B" } } } }
                                       "button_b" { "activators" { "Full_Press" { "bindings" { "binding" "xinput_button A" } } } } } }
            "group" { "id" "2" "inputs" { "button_a" { "activators" { "Full_Press" { "bindings" { "binding" "xinput_button X" } } } } } }
            "group" { "id" "3" "inputs" { "button_a" { "activators" { "Full_Press" { "bindings" { "binding" "xinput_button Y" } } } } } }
            "aurora_bindings" { "RB" "pad LB" }
            "vendor" { "field" "1" "field" "2" }
        }"#;
        let mut doc = LayoutDocument::parse(source).unwrap();
        let original = doc.write();
        let default = doc.legacy_map();
        assert_eq!(default.0.get(&A), Some(&vec![Output::Pad(B)]));
        assert_eq!(default.0.get(&B), Some(&vec![Output::Pad(A)]));
        let overlay = doc.legacy_map_for_set(None, &["Overlay"]).unwrap();
        assert_eq!(overlay.0.get(&A), Some(&vec![Output::Pad(Y)]));
        assert!(!overlay.0.contains_key(&B)); // The layer replaces the source, not individual outputs.
        assert_eq!(overlay.0.get(&RB), Some(&vec![Output::Pad(LB)]));
        assert!(doc.legacy_map_for_set(Some("Overlay"), &[]).is_none());
        assert!(doc.legacy_map_for_set(Some("RemovedSet"), &[]).is_none());
        assert_eq!(doc.legacy_map_for_set(None, &["RemovedLayer"]), Some(default.clone()));
        assert_eq!(doc.write(), original);
        doc.set_legacy_startup_set(Some("Drive")).unwrap();
        let mut reopened = LayoutDocument::parse(&doc.write()).unwrap();
        assert_eq!(reopened.custom_legacy_startup_set(), Some("Drive"));
        assert_eq!(reopened.legacy_map().0.get(&A), Some(&vec![Output::Pad(X)]));
        assert_eq!(reopened.legacy_map_for_set(Some("Walk"), &[]), Some(default));
        reopened.set_legacy_startup_set(None).unwrap();
        assert_eq!(reopened.write(), original);
    }

    #[test]
    fn w42_ambiguous_malformed_or_layer_edits_leave_bytes_unchanged() {
        let mut doc = LayoutDocument::parse(SOURCE).unwrap();
        let before = doc.write();
        assert!(doc.add_action_set("default").is_err());
        assert!(doc.add_action_set("  ").is_err());
        assert!(doc.rename_action_set("Layer","Not a base set").is_err());
        assert!(doc.set_legacy_startup_set(Some("Layer")).is_err());
        assert_eq!(doc.write(),before);
        for extra in [r#""preset" { "name" "default" "id" "11" }"#,
            r#""preset" { "name" "Other" "id" "2" }"#,
            r#""actions" { }"#, r#""preset" { "name" "X" "Name" "Y" }"#] {
            let mut doc = LayoutDocument::parse(&format!("{} {} }}",
                SOURCE.trim_end().strip_suffix('}').unwrap(),extra)).unwrap();
            let before = doc.write();
            assert!(doc.add_action_set("Vehicle").is_err());
            assert_eq!(doc.write(),before);
        }
    }
}
