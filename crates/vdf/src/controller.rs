//! Ordered Steam controller documents and the legacy bindings shared by the
//! desktop editor and the game bridge.
mod action_set_copy;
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
        self.resolve_display_title(self.mappings().str("title")?.trim())
    }

    /// Resolve a caption using this document's localization table without
    /// changing its source token or identity. Callers can supply a stable
    /// display fallback when a title is blank or has no translation.
    pub fn resolve_display_title<'a>(&'a self, raw: &'a str) -> Option<&'a str> {
        let title = raw.trim();
        if title.is_empty() { return None; }
        if let Some(token) = title.strip_prefix('#') {
            if token.trim().is_empty() { return None; }
            if let Some(loc) = self.mappings().obj("localization") {
                if let Some(val) = loc.obj("english").and_then(|lang| lookup_localized(lang, token, title)) {
                    return Some(val);
                }
                for (_, lang_val) in loc.iter() {
                    if let Some(val) = lang_val.as_obj().and_then(|lang| lookup_localized(lang, token, title)) {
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
            if let Some(ordinary)=value.as_obj().and_then(|p|p.obj(ORDINARY_BINDINGS)){
                let local=Count{bindings:ordinary.0.len(),actions:ordinary.0.len()};
                count.add(local);
                definitions.add(local);
                definitions.check(MAX_BINDINGS)?;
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

    /// The legacy default can be an explicit document option or id zero,
    /// independently of native preset order. Admission must use this very
    /// selection, not guess from a row number or a translated title.
    fn legacy_startup_preset(&self) -> Option<&Obj> {
        let m = self.mappings();
        let bases = || m.iter().filter(|(k, _)| k.eq_ignore_ascii_case("preset"))
            .filter_map(|(_, v)| v.as_obj()).filter(|p| !p.str("name").is_some_and(|name|
                m.iter().any(|(k, v)| k.eq_ignore_ascii_case("action_layers")
                    && v.as_obj().is_some_and(|defs| defs.get(name).is_some()))));
        let selected = self.custom_legacy_startup_set().filter(|wanted|
            self.editable_action_sets().is_ok_and(|sets| sets.iter().any(|(id, _)| id == *wanted)));
        selected.and_then(|key| bases().find(|p| p.str("name") == Some(key)))
            .or_else(|| bases().find(|p| p.str("id") == Some("0")))
            .or_else(|| bases().next())
    }

    pub fn effective_legacy_startup_key(&self) -> Option<&str> {
        self.legacy_startup_preset()?.str("name")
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
            self.legacy_startup_preset()
        };

        let mut active = base_preset.map_or_else(Vec::new, |p| legacy_group_links(p, &groups));
        let mut ordinary=base_preset.and_then(|p|p.str("name"))
            .map(|parent|scoped_ordinary(self,parent,None)).unwrap_or_default();
        if let Some(base)=base_preset {
            for name in layers {
                let Some(layer) = is_layer(name).then(|| named(name)).flatten() else { continue };
                // The parent field is only our private authored contract. Old
                // imports retain the existing explicit-layer projection.
                let scope = self.action_layer_scope(name);
                if !scope.permits(base.str("name")) { continue; }
                let authored = matches!(scope, ActionLayerScope::Private(_));
                let links = legacy_group_links(layer, &groups);
                let sources: std::collections::HashSet<_> = links.iter().map(|(source, _)| *source).collect();
                active.retain(|(source, _)| !sources.contains(source));
                ordinary.retain(|control,_|!sources.contains(control.steam().0));
                active.extend(links);
                if authored && let Some(parent)=base.str("name") {ordinary.extend(scoped_ordinary(self,parent,Some(name)));}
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
        // Private ordinary overrides are scoped to the exact compiled base
        // and admitted active layers, never the document-level binding bank.
        for (input,output) in ordinary {map.0.insert(input,vec![output]);}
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



// Private authored layer metadata. Imported action_layers remain readable;
// only layers made with this explicit parent/key contract are editable.
const LAYER_PARENT: &str = "aurora_parent_set_key";
const LAYER_COUNTER: &str = "aurora_layer_serial";
const LAYER_VERSION: &str = "aurora_layer_author_version";
const ORDINARY_BINDINGS: &str = "aurora_ordinary_bindings";

/// A missing/ambiguous private parent is not a marker-free imported layer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ActionLayerScope {
    Imported,
    Private(String),
    Unverified,
}

impl ActionLayerScope {
    pub fn permits(&self, base: Option<&str>) -> bool {
        match self {
            Self::Imported => true,
            Self::Private(parent) => Some(parent.as_str()) == base,
            Self::Unverified => false,
        }
    }
}

impl LayoutDocument {
    pub fn editable_action_layers(&self) -> SetEditResult<Vec<(String, String, String)>> {
        let bases = self.editable_action_sets()?;
        let m = self.mappings();
        let Some(defs) = set_obj(m, "action_layers")? else { return Ok(vec![]); };
        let mut out = Vec::new();
        let counter = set_str(m, LAYER_COUNTER)?.map(|v| v.parse::<u32>().ok()
            .filter(|n| n.to_string() == v).ok_or("invalid layer serial")).transpose()?.unwrap_or(0);
        for (_, value) in m.iter().filter(|(k,_)| *k=="preset") {
            let p = value.as_obj().ok_or("invalid preset")?;
            let key = set_str(p,"name")?.ok_or("missing stable preset key")?;
            let Some(def) = defs.get(key).and_then(Value::as_obj) else { continue; };
            let Some(version) = set_str(def,LAYER_VERSION)? else { continue; };
            let parent = set_str(def,LAYER_PARENT)?.ok_or("missing private layer parent")?;
            let serial = key.strip_prefix("AuroraLayer_").and_then(|n|n.parse::<u32>().ok())
                .filter(|n| *n>0 && *n<=counter && format!("AuroraLayer_{n}")==key);
            if version!="1" || serial.is_none() || !bases.iter().any(|(id,_)| id==parent) {
                return Err("unverified private layer ownership");
            }
            out.push((key.to_owned(),set_str(def,"title")?.unwrap_or(key).to_owned(),parent.to_owned()));
        }
        Ok(out)
    }

    fn with_authored_layer_edit<T>(&mut self, edit: impl FnOnce(&mut Obj)->SetEditResult<T>) -> SetEditResult<T> {
        let mut draft=self.clone();
        let value=draft.with_set_edit(edit)?;
        draft.editable_action_layers()?;
        *self=draft;
        Ok(value)
    }

    fn authored_layer_marker(&self, key: &str) -> bool {
        self.mappings().iter().filter(|(k, _)| k.eq_ignore_ascii_case("action_layers"))
            .filter_map(|(_, defs)| defs.as_obj()).flat_map(Obj::iter)
            .filter(|(name, _)| name.eq_ignore_ascii_case(key))
            .filter_map(|(_, def)| def.as_obj())
            .any(|d| d.get(LAYER_VERSION).is_some() || d.get(LAYER_PARENT).is_some())
    }

    pub fn action_layer_scope(&self, key: &str) -> ActionLayerScope {
        if !self.authored_layer_marker(key) { return ActionLayerScope::Imported; }
        self.authored_layer_parent(key).map_or(ActionLayerScope::Unverified, ActionLayerScope::Private)
    }

    fn authored_layer_parent(&self, key: &str) -> Option<String> {
        self.editable_action_layers().ok()?.into_iter().find(|(id,_,_)| id==key).map(|(_,_,p)|p)
    }

    fn layer_title_ok(&self, target: Option<&str>, title: &str) -> SetEditResult<()> {
        if !set_title_valid(title) { return Err("invalid layer title"); }
        if self.editable_action_sets()?.iter().any(|(_,t)|t.eq_ignore_ascii_case(title))
            || self.mappings().obj("action_layers").into_iter().flat_map(Obj::iter).any(|(key,v)|
                target!=Some(key) && v.as_obj().and_then(|o|o.str("title")).unwrap_or(key).eq_ignore_ascii_case(title))
        { return Err("duplicate layer title"); }
        Ok(())
    }

    /// Allocate a never-reused local layer key. The monotonic serial remains
    /// in the document after removal; neither a caption nor a row is identity.
    pub fn add_authored_layer(&mut self, parent: &str, title: &str) -> SetEditResult<String> {
        self.editable_action_layers()?;
        if !self.editable_action_sets()?.iter().any(|(id,_)|id==parent) { return Err("unknown layer parent"); }
        self.layer_title_ok(None,title)?;
        let key = self.with_authored_layer_edit(|m| {
            let presets: Vec<_> = m.iter().filter(|(k,_)| *k=="preset").filter_map(|(_,v)|v.as_obj()).collect();
            if presets.len() >= MAX_SETS { return Err("too many presets"); }
            let serial = set_str(m,LAYER_COUNTER)?.map(|s|s.parse::<u32>().ok()
                .filter(|n|n.to_string()==s).ok_or("invalid layer serial")).transpose()?.unwrap_or(0);
            let mut n = serial;
            let key = loop {
                n = n.checked_add(1).ok_or("layer keys exhausted")?;
                let key = format!("AuroraLayer_{n}");
                if !presets.iter().any(|p|p.str("name").is_some_and(|v|v.eq_ignore_ascii_case(&key)))
                    && !["actions","action_layers"].iter().any(|k|m.obj(k).is_some_and(|o|o.get(&key).is_some()))
                { break key; }
            };
            let id = presets.iter().filter_map(|p|p.u64("id")).max().unwrap_or(0).checked_add(1)
                .filter(|n|*n<=u64::from(u32::MAX)).ok_or("preset ids exhausted")?;
            edit_text(m,LAYER_COUNTER,&n.to_string());
            edit_obj(m,"action_layers")?.0.push((key.clone(),Value::Obj(Obj::default()
                .with("title",title).with(LAYER_VERSION,"1").with(LAYER_PARENT,parent))));
            m.0.push(("preset".into(),Value::Obj(Obj::default().with("id",id.to_string())
                .with("name",key.as_str()).with_obj("group_source_bindings",Obj::default()))));
            Ok(key)
        })?;
        Ok(key)
    }

    pub fn rename_authored_layer(&mut self, parent: &str, key: &str, title: &str) -> SetEditResult<()> {
        if self.authored_layer_parent(key).as_deref()!=Some(parent) { return Err("layer ownership changed"); }
        self.layer_title_ok(Some(key),title)?;
        if self.editable_action_layers()?.iter().any(|(id,t,p)|id==key && t==title && p==parent){return Ok(());}
        self.with_authored_layer_edit(|m| {
            edit_text(edit_obj(edit_obj(m,"action_layers")?,key)?,"title",title);
            Ok(())
        })
    }

    /// Only the original author-owned definition and preset can disappear.
    /// A reference or unknown field leaves the entire document unchanged.
    pub fn remove_authored_layer(&mut self, parent: &str, key: &str) -> SetEditResult<()> {
        if self.authored_layer_parent(key).as_deref()!=Some(parent) { return Err("layer ownership changed"); }
        let m = self.mappings();
        let def = m.obj("action_layers").and_then(|defs|defs.obj(key)).ok_or("missing layer definition")?;
        let preset = m.iter().filter(|(k,_)|*k=="preset").filter_map(|(_,v)|v.as_obj())
            .find(|p|p.str("name")==Some(key)).ok_or("missing layer preset")?;
        if def.iter().any(|(k,_)| !["title",LAYER_VERSION,LAYER_PARENT].contains(&k))
            || preset.iter().any(|(k,_)| !["name","id","group_source_bindings",ORDINARY_BINDINGS].contains(&k))
            || set_obj(preset,"group_source_bindings")?.is_some_and(|o|!o.0.is_empty())
            || set_obj(preset,ORDINARY_BINDINGS)?.is_some_and(|o|o.iter().any(|(k,v)|
                Control::named(k).is_none_or(|c|!is_ordinary_control(c) || o.iter().filter(|(name,_)|Control::named(name)==Some(c)).count()!=1)
                    || v.as_str().and_then(Output::parse).is_none_or(|out|!is_ordinary_output(&out))))
        { return Err("layer contains imported or unknown data"); }
        // Inspect all surviving keys/values, including opaque commands. Do not
        // delete a layer that another action source might still reference.
        let mut draft = self.clone();
        let dm = edit_obj(&mut draft.0,"controller_mappings")?;
        edit_obj(dm,"action_layers")?.0.retain(|(k,_)|k!=key);
        dm.0.retain(|(k,v)| !(k=="preset" && v.as_obj().is_some_and(|p|p.str("name")==Some(key))));
        fn refers(o:&Obj,key:&str)->bool {
            fn token(s:&str,key:&str)->bool { s.split(|c:char| !c.is_ascii_alphanumeric() && c!='_')
                .any(|part|part.eq_ignore_ascii_case(key)) }
            o.iter().any(|(k,v)| token(k,key) || match v {
                Value::Str(s)=>token(s,key), Value::Obj(o)=>refers(o,key),
            })
        }
        if refers(&draft.0,key) { return Err("layer is still referenced"); }
        self.with_authored_layer_edit(|m| {
            edit_obj(m,"action_layers")?.0.retain(|(k,_)|k!=key);
            m.0.retain(|(k,v)| !(k=="preset" && v.as_obj().is_some_and(|p|p.str("name")==Some(key))));
            Ok(())
        })
    }

    fn ordinary_target(&self, parent:&str, layer:Option<&str>) -> SetEditResult<&Obj> {
        if !self.editable_action_sets()?.iter().any(|(id,_)|id==parent) { return Err("unknown base set"); }
        if let Some(key)=layer && self.authored_layer_parent(key).as_deref()!=Some(parent) {
            return Err("layer ownership changed");
        }
        self.mappings().iter().filter(|(k,_)|*k=="preset").filter_map(|(_,v)|v.as_obj())
            .find(|p| p.str("name")==Some(layer.unwrap_or(parent))).ok_or("missing preset")
    }

    /// Inspect only the actual chosen preset and its parent source. Opaque,
    /// multiple or timed activators stay read-only, never reinterpreted as Pad.
    pub fn authored_ordinary_binding(&self,parent:&str,layer:Option<&str>,control:Control)
        -> Result<Option<Output>, &'static str>
    {
        if !is_ordinary_control(control) { return Err("unsupported ordinary control"); }
        let target=self.ordinary_target(parent,layer)?;
        let base=self.ordinary_target(parent,None)?;
        let m=self.mappings();
        let source=control.steam().0;
        let input=control.steam().1;
        for preset in [base,target] {
            let links=set_obj(preset,"group_source_bindings")?;
            let mut matching=links.into_iter().flat_map(Obj::iter).filter(|(_,v)|
                v.as_str().is_some_and(|s|s.split_whitespace().next()==Some(source)));
            if let Some((id,link))=matching.next() {
                if matching.next().is_some() || link.as_str()!=Some(format!("{source} active").as_str()) {
                    return Err("ambiguous ordinary source");
                }
                let mut groups=m.iter().filter(|(k,_)|*k=="group").filter_map(|(_,v)|v.as_obj()).filter(|g|g.str("id")==Some(id));
                let group=groups.next().ok_or("unresolved ordinary source")?;
                if groups.next().is_some() || group.get("gameactions").is_some() { return Err("native or ambiguous ordinary source"); }
                if let Some(raw)=set_obj(group,"inputs")?.map(|o|set_value(o,input)).transpose()?.flatten() {
                    let row=raw.as_obj().ok_or("unknown ordinary source")?;
                    let activators=set_obj(row,"activators")?.ok_or("unknown activator")?;
                    if row.iter().any(|(k,_)|k!="activators"){return Err("unknown ordinary input properties");}
                    if activators.0.len()!=1 || activators.0[0].0!="Full_Press" { return Err("advanced activator is read-only"); }
                    let activator=activators.0[0].1.as_obj().ok_or("invalid activator")?;
                    let bindings=set_obj(activator,"bindings")?.ok_or("unknown bindings")?;
                    if activator.iter().any(|(k,_)|k!="bindings"){return Err("advanced activator properties are read-only");}
                    if bindings.0.len()!=1 || bindings.0[0].0!="binding"
                        || bindings.0[0].1.as_str().and_then(Output::parse).is_none_or(|out| !is_ordinary_output(&out)) {
                        return Err("unsupported ordinary command");
                    }
                }
            }
        }
        let read = |obj:Option<&Obj>| -> SetEditResult<Option<Output>> {
            let Some(obj)=obj else {return Ok(None);};
            let mut matching=obj.iter().filter(|(k,_)|Control::named(k)==Some(control));
            let Some((_,v))=matching.next() else {return Ok(None);};
            if matching.next().is_some() {return Err("ambiguous ordinary override");}
            let out=v.as_str().and_then(Output::parse).filter(is_ordinary_output).ok_or("unsupported ordinary override")?;
            Ok(Some(out))
        };
        read(set_obj(m,"aurora_bindings")?)?;
        read(set_obj(base,ORDINARY_BINDINGS)?)?;
        read(set_obj(target,ORDINARY_BINDINGS)?)
    }

    pub fn set_authored_ordinary_binding(&mut self,parent:&str,layer:Option<&str>,control:Control,output:Option<&Output>) -> SetEditResult<()> {
        let previous=self.authored_ordinary_binding(parent,layer,control)?;
        if output.is_some_and(|o|!is_ordinary_output(o)) {return Err("unsupported ordinary output");}
        if previous.as_ref()==output {return Ok(());}
        let key=layer.unwrap_or(parent);
        self.with_authored_layer_edit(|m|{
            let preset=m.0.iter_mut().filter(|(k,_)|k.as_str()=="preset").filter_map(|(_,v)|match v{Value::Obj(o)=>Some(o),_=>None})
                .find(|p|p.str("name")==Some(key)).ok_or("missing preset")?;
            let bindings=edit_obj(preset,ORDINARY_BINDINGS)?;
            if let Some(out)=output {
                if let Some((_,v))=bindings.0.iter_mut().find(|(k,_)|Control::named(k)==Some(control)) {
                    *v=Value::Str(out.encode());
                }else{bindings.0.push((control.name().into(),Value::Str(out.encode())));}
            }
            else {bindings.0.retain(|(k,_)|Control::named(k)!=Some(control));}
            Ok(())
        })
    }
}

fn is_ordinary_control(c:Control)->bool {
    matches!(c,Control::A|Control::B|Control::X|Control::Y|Control::LB|Control::RB)
}
fn is_ordinary_output(out:&Output)->bool {
    match out { Output::Unassigned=>true, Output::Pad(c)=>c.button()!=0, _=>false }
}
fn scoped_ordinary(doc:&LayoutDocument,parent:&str,layer:Option<&str>)->std::collections::BTreeMap<Control,Output>{
    let mut out=std::collections::BTreeMap::new();
    let Ok(preset)=doc.ordinary_target(parent,layer) else {return out;};
    let Some(bindings)=preset.obj(ORDINARY_BINDINGS) else {return out;};
    for (key,_) in bindings.iter() {
        let Some(control)=Control::named(key).filter(|c|is_ordinary_control(*c)) else {continue;};
        if bindings.iter().filter(|(k,_)|Control::named(k)==Some(control)).count()!=1 {continue;}
        if let Ok(Some(target))=doc.authored_ordinary_binding(parent,layer,control){out.insert(control,target);}
    }
    out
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

#[cfg(test)]
mod w52_authored_layer_tests {
    use super::*;
    use Control::*;
    const FIXTURE:&str=r#""controller_mappings" {
        "action_layers" { "Imported" { "title" "Original layer" } }
        "preset" { "id" "0" "name" "Walk" "group_source_bindings" { "1" "button_diamond active" } }
        "preset" { "id" "1" "name" "Drive" "group_source_bindings" { "2" "button_diamond active" } }
        "preset" { "id" "2" "name" "Imported" "unknown" "a" "unknown" "b" }
        "group" { "id" "1" "inputs" {
            "button_a" { "activators" { "Full_Press" { "bindings" { "binding" "xinput_button B" } } } }
            "button_b" { "activators" { "Full_Press" { "bindings" { "binding" "xinput_button A" } } } }
        } }
        "group" { "id" "2" "inputs" {
            "button_a" { "activators" { "Full_Press" { "bindings" { "binding" "xinput_button X" } } } }
            "button_y" { "activators" { "Long_Press" { "bindings" { "binding" "xinput_button A" } } } }
        } }
        "aurora_bindings" { "RB" "pad LB" }
        "vendor" { "field" "1" "field" "2" }
    }"#;

    #[test]
    fn w52_private_layer_parent_and_ordinary_scope_roundtrip(){
        let mut doc=LayoutDocument::parse(FIXTURE).unwrap();
        let original=doc.clone();
        let aux=doc.add_authored_layer("Walk","Overlay").unwrap();
        assert_eq!(doc.editable_action_layers().unwrap(),vec![(aux.clone(),"Overlay".into(),"Walk".into())]);
        assert!(doc.rename_authored_layer("Drive",&aux,"New").is_err());
        assert!(doc.rename_authored_layer("Walk","Imported","New").is_err());
        doc.set_authored_ordinary_binding("Drive",None,A,Some(&Output::Pad(Y))).unwrap();
        doc.set_authored_ordinary_binding("Walk",Some(&aux),A,Some(&Output::Pad(X))).unwrap();
        let mut doc=LayoutDocument::parse(&doc.write()).unwrap();
        assert_eq!(doc.legacy_map_for_set(Some("Walk"),&[]).unwrap().0[&A],vec![Output::Pad(B)]);
        let active=doc.legacy_map_for_set(Some("Walk"),&[&aux]).unwrap();
        assert_eq!(active.0[&A],vec![Output::Pad(X)]);
        assert_eq!(active.0[&B],vec![Output::Pad(A)]);
        assert_eq!(active.0[&RB],vec![Output::Pad(LB)]);
        assert_eq!(doc.legacy_map_for_set(Some("Drive"),&[&aux]).unwrap().0[&A],vec![Output::Pad(Y)]);
        assert!(doc.set_authored_ordinary_binding("Drive",Some(&aux),A,Some(&Output::Pad(B))).is_err());
        assert!(doc.set_authored_ordinary_binding("Drive",None,Y,Some(&Output::Pad(B))).is_err());
        assert_eq!(doc.mappings().get("vendor"),original.mappings().get("vendor"));
        assert_eq!(doc.mappings().get("aurora_bindings"),original.mappings().get("aurora_bindings"));
        assert_eq!(doc.mappings().obj("action_layers").unwrap().get("Imported"),original.mappings().obj("action_layers").unwrap().get("Imported"));
        doc.rename_authored_layer("Walk",&aux,"Overlay Renamed").unwrap();
        doc.remove_authored_layer("Walk",&aux).unwrap();
        assert!(doc.editable_action_layers().unwrap().is_empty());
        let next=doc.add_authored_layer("Walk","Next").unwrap();
        assert_ne!(aux,next);
        assert_eq!(doc.legacy_map_for_set(Some("Walk"),&[&aux]).unwrap(),original.legacy_map_for_set(Some("Walk"),&[]).unwrap());
    }

    #[test]
    fn w52_private_layer_delete_rejects_references_and_unknown_fields(){
        let mut doc=LayoutDocument::parse(FIXTURE).unwrap();
        let key=doc.add_authored_layer("Walk","Overlay").unwrap();
        let m=edit_obj(&mut doc.0,"controller_mappings").unwrap();
        edit_text(edit_obj(m,"vendor").unwrap(),"binding",&format!("hold_action_set_layer {key}"));
        let before=doc.write();
        assert!(doc.remove_authored_layer("Walk",&key).is_err());
        assert_eq!(doc.write(),before);
        let m=edit_obj(&mut doc.0,"controller_mappings").unwrap();
        edit_obj(m,"vendor").unwrap().0.retain(|(k,_)|k!="binding");
        edit_text(edit_obj(edit_obj(m,"action_layers").unwrap(),&key).unwrap(),"foreign_field","unknown");
        let before=doc.write();
        assert!(doc.remove_authored_layer("Walk",&key).is_err());
        assert_eq!(doc.write(),before);
    }
}

#[cfg(test)]
mod w53_local_template_profile_tests {
    use super::*;

    const TEMPLATE: &str = r##"
        "controller_mappings"
        {
            "version" "3"
            "controller_type" "controller_xboxone"
            "title" "#template_title"
            "localization"
            {
                "english" { "template_title" "   " }
                "schinese" { "#template_title" " 桌面手柄模板 " "set_title" "探索模式" }
            }
            "actions"
            {
                "menu" { "title" "菜单 · 試験" "opaque" "保留" }
                "explore" { "title" "#set_title" "future_field" { "codec" "v2" } }
                "scratch" { "unsupported_field" "still here" }
            }
            "group"
            {
                "id" "9"
                "mode" "four_buttons"
                "inputs"
                {
                    "button_a"
                    {
                        "activators"
                        {
                            "full_press"
                            {
                                "bindings"
                                {
                                    "binding" "key_press Z"
                                    "future_value" { "note" "不要丢弃" }
                                    "binding" "key_press A"
                                    "binding" "future_command opaque-payload"
                                }
                            }
                            "full_press" { "bindings" { "binding" "key_press Z" } }
                        }
                    }
                }
            }
            "preset" { "id" "1" "name" "menu" }
            "preset" { "id" "0" "name" "explore" "group_source_bindings" { "9" "button_diamond active" } }
            "preset" { "id" "2" "name" "scratch" }
            "vendor_field" { "key" "甲" "key" "乙" }
        }
    "##;

    #[test]
    fn local_template_keeps_ordered_duplicate_commands_and_unrecognized_fields() {
        let source = LayoutDocument::parse(TEMPLATE).unwrap();
        let reopened = LayoutDocument::parse(&source.write()).unwrap();
        for doc in [&source, &reopened] {
            let input = doc
                .mappings()
                .path(&["group", "inputs", "button_a"])
                .unwrap();
            assert_eq!(
                commands(input).collect::<Vec<_>>(),
                [
                    "key_press Z",
                    "key_press A",
                    "future_command opaque-payload",
                    "key_press Z",
                ],
            );
            let active = doc.legacy_map_for_set(Some("explore"), &[]).unwrap();
            assert_eq!(
                active.0.get(&Control::A).unwrap(),
                &[Output::Key(0x5a), Output::Key(0x41), Output::Key(0x5a)],
            );
            assert!(
                doc.legacy_map_for_set(Some("menu"), &[])
                    .unwrap()
                    .0
                    .is_empty()
            );
            assert_eq!(
                doc.mappings()
                    .obj("vendor_field")
                    .unwrap()
                    .iter()
                    .filter_map(|(k, v)| v.as_str().map(|s| (k, s)))
                    .collect::<Vec<_>>(),
                [("key", "甲"), ("key", "乙")],
            );
        }
        assert_eq!(reopened, source);
        assert_eq!(reopened.write(), source.write());
    }

    #[test]
    fn local_template_preserves_localized_names_and_explicit_fallbacks() {
        let source = LayoutDocument::parse(TEMPLATE).unwrap();
        let reopened = LayoutDocument::parse(&source.write()).unwrap();
        for doc in [&source, &reopened] {
            assert_eq!(doc.title(), Some("桌面手柄模板"));
            // Preserve imported caption tokens; consumer display resolution is separate.
            assert_eq!(
                doc.editable_action_sets().unwrap(),
                [
                    ("menu".into(), "菜单 · 試験".into()),
                    ("explore".into(), "#set_title".into()),
                    ("scratch".into(), "scratch".into()),
                ],
            );
            assert_eq!(
                doc.mappings()
                    .path(&["localization", "schinese"])
                    .unwrap()
                    .str("set_title"),
                Some("探索模式"),
            );
            assert_eq!(doc.effective_legacy_startup_key(), Some("explore"));
        }

        let missing = TEMPLATE.replacen(
            r##""title" "#template_title""##,
            r##""title" "#missing""##,
            1,
        );
        let missing = LayoutDocument::parse(&missing).unwrap();
        assert_eq!(missing.title(), None);
        assert_eq!(
            LayoutDocument::parse(&missing.write())
                .unwrap()
                .mappings()
                .str("title"),
            Some("#missing"),
        );
    }
}
