//! What the numbered parts of a controller mean, from SDL's `SDL_gamepad.c`.
//!
//! A mapping is a text such as `<guid>,<name>,a:b0,leftx:a0,dpup:h0.1,`. Each
//! field says which gamepad part a joystick part is: `b` for a button, `a` for
//! an axis and `h` for a hat's direction.

use crate::drivers::sinput;
use crate::ids::*;
use crate::models;
use crate::types::{Axis, Button, FaceStyle, GamepadKind};
use crate::{Error, Guid, joystick::hat};

const AXIS_MIN: i32 = i16::MIN as i32;
const AXIS_MAX: i32 = i16::MAX as i32;

/// The joystick's side of a binding. A minimum above the maximum means that
/// the axis is turned around.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Input {
    Axis { axis: usize, min: i32, max: i32 },
    Button(usize),
    Hat { hat: usize, mask: u8 },
}

/// The gamepad's side of a binding.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Output {
    Axis { axis: Axis, min: i32, max: i32 },
    Button(Button),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Binding {
    pub input: Input,
    pub output: Output,
}

impl Output {
    /// Whether both are the same button or axis, whichever part of it.
    pub fn is_same_part(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Axis { axis: a, .. }, Self::Axis { axis: b, .. }) => a == b,
            (Self::Button(a), Self::Button(b)) => a == b,
            _ => false,
        }
    }
}

/// Whether `value` is between the two, whichever is the larger one.
pub(crate) fn is_between(value: i32, min: i32, max: i32) -> bool {
    (min.min(max)..=min.max(max)).contains(&value)
}

impl Binding {
    /// What an axis value means for an axis on the other side.
    pub fn scale(value: i32, from: (i32, i32), to: (i32, i32)) -> i32 {
        if from == to {
            return value;
        }
        let part = (value - from.0) as f32 / (from.1 - from.0) as f32;
        to.0 + (part * (to.1 - to.0) as f32) as i32
    }

    /// Whether an axis is far enough for the button that it is mapped to.
    pub fn is_pressed(value: i32, min: i32, max: i32) -> bool {
        let threshold = min + (max - min) / 2;
        if max < min {
            value <= threshold
        } else {
            value >= threshold
        }
    }

    /// Parses one field, `SDL_PrivateParseGamepadElement`. `None` if it is no
    /// binding.
    fn parse(output: &str, input: &str) -> Option<Self> {
        let (half, name) = take_sign(output);
        let output = if let Some(axis) = Axis::from_name(name) {
            let (min, max) = if axis.is_trigger() {
                (0, AXIS_MAX)
            } else {
                half_range(half)
            };
            Output::Axis { axis, min, max }
        } else {
            Output::Button(Button::from_name(output)?)
        };

        let (half, input) = take_sign(input);
        let (input, is_inverted) = match input.strip_suffix('~') {
            Some(input) => (input, true),
            None => (input, false),
        };
        let kind = input.chars().next()?;
        let rest = &input[kind.len_utf8()..];
        let input = match kind {
            'a' => {
                let (min, max) = half_range(half);
                let (min, max) = if is_inverted { (max, min) } else { (min, max) };
                let axis = rest.parse().ok()?;
                Input::Axis { axis, min, max }
            }
            'b' => Input::Button(rest.parse().ok()?),
            'h' => {
                let (hat, mask) = rest.split_once('.')?;
                Input::Hat {
                    hat: hat.parse().ok()?,
                    mask: mask.parse().ok()?,
                }
            }
            _ => return None,
        };
        Some(Self { input, output })
    }
}

fn take_sign(s: &str) -> (Option<char>, &str) {
    match s.chars().next() {
        Some(sign @ ('+' | '-')) => (Some(sign), &s[1..]),
        _ => (None, s),
    }
}

fn half_range(half: Option<char>) -> (i32, i32) {
    match half {
        Some('+') => (0, AXIS_MAX),
        Some(_) => (0, AXIS_MIN),
        None => (AXIS_MIN, AXIS_MAX),
    }
}

/// The parts of all XInput controllers, from SDL's `SDL_gamepad_db.h`.
const XINPUT: &str = "a:b0,b:b1,back:b6,dpdown:h0.4,dpleft:h0.8,dpright:h0.2,dpup:h0.1,\
    guide:b10,leftshoulder:b4,leftstick:b8,lefttrigger:a2,leftx:a0,lefty:a1,\
    rightshoulder:b5,rightstick:b9,righttrigger:a5,rightx:a3,righty:a4,start:b7,x:b2,y:b3,";

/// The parts of a GameCube controller at an adapter.
const GAMECUBE: &str = "a:b0,b:b2,dpdown:b6,dpleft:b4,dpright:b5,dpup:b7,lefttrigger:a4,\
    leftx:a0,lefty:a1~,rightshoulder:b9,righttrigger:a5,rightx:a2,righty:a3~,start:b8,x:b1,y:b3,\
    misc3:b11,misc4:b10,hint:!SDL_GAMECONTROLLER_USE_GAMECUBE_LABELS:=1,";

/// How one controller's parts are named.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Mapping {
    /// The name in the mapping, `*` for the controller's own.
    pub name: String,
    /// The fields after the name.
    pub fields: String,
    pub bindings: Vec<Binding>,
    /// The family, if the mapping has one.
    pub kind: Option<GamepadKind>,
    pub face_style: Option<FaceStyle>,
    /// Whether it comes from the driver because there was no other.
    pub is_fallback: bool,
}

impl Mapping {
    fn new(name: &str, fields: &str, guid: Guid) -> Self {
        let mut bindings: Vec<Binding> = Vec::new();
        for field in fields.split(',') {
            let field = field.replace(' ', "");
            let Some((output, input)) = field.split_once(':') else {
                continue;
            };
            if let Some(binding) = Binding::parse(output, input)
                && !bindings.contains(&binding)
            {
                bindings.push(binding);
            }
        }
        if guid.is_hid() {
            fix_old_hid_bindings(&mut bindings);
        }
        let face_style = field(fields, "face").and_then(FaceStyle::from_name);
        let face_style = face_style
            .or_else(|| {
                let is_axby = fields.contains("SDL_GAMECONTROLLER_USE_GAMECUBE_LABELS");
                is_axby.then_some(FaceStyle::Axby)
            })
            .or_else(|| {
                let is_bayx = fields.contains("SDL_GAMECONTROLLER_USE_BUTTON_LABELS");
                is_bayx.then_some(FaceStyle::Bayx)
            });
        Self {
            name: name.to_owned(),
            fields: fields.to_owned(),
            bindings,
            kind: field(fields, "type").and_then(GamepadKind::from_name),
            face_style,
            is_fallback: false,
        }
    }

    /// The mapping for controllers whose drivers read HID reports, which all
    /// have the same order of parts. `SDL_CreateMappingForHIDAPIGamepad`.
    fn for_hid(guid: Guid, kind: Option<GamepadKind>) -> Self {
        let id = (guid.vendor_id(), guid.product_id());
        if id.0 == VENDOR_NINTENDO
            && let Some(fields) = nintendo_fields(guid.driver_type())
        {
            return Self::new("*", fields, guid);
        }
        if GAMECUBE_ADAPTERS.contains(&id) {
            return Self::new("*", GAMECUBE, guid);
        }
        if SINPUT_CONTROLLERS.contains(&id) {
            let fields = sinput::mapping_fields(guid.version(), guid.driver_type());
            return Self::new("*", &fields, guid);
        }
        let known = models::find(id.0, id.1).map(|(kind, _)| kind);
        let kind = kind.or(known).unwrap_or(GamepadKind::Standard);
        let is_nintendo_style = matches!(
            id,
            (
                VENDOR_8BITDO,
                SF30_PRO
                    | SF30_PRO_BT
                    | SN30_PRO
                    | SN30_PRO_BT
                    | PRO_2
                    | PRO_2_BT
                    | PRO_3
                    | ULTIMATE_2_BT
            )
        );
        let faces = if is_nintendo_style {
            "a:b1,b:b0,x:b3,y:b2,hint:!SDL_GAMECONTROLLER_USE_BUTTON_LABELS:=1,"
        } else if kind == GamepadKind::GameCube {
            "a:b0,b:b2,x:b1,y:b3,hint:!SDL_GAMECONTROLLER_USE_GAMECUBE_LABELS:=1,"
        } else {
            "a:b0,b:b1,x:b2,y:b3,"
        };
        let others = match id {
            (VENDOR_8BITDO, PRO_2 | PRO_2_BT) => "paddle1:b14,paddle2:b13,",
            (VENDOR_8BITDO, PRO_3 | ULTIMATE_2_BT | ULTIMATE_2_WIRELESS) => {
                "paddle1:b12,paddle2:b11,paddle3:b14,paddle4:b13,"
            }
            (
                VENDOR_8BITDO,
                ULTIMATE_2C_WIRED | ULTIMATE_2C_WIRELESS | ULTIMATE_2C_WIRELESS_2_4G,
            ) => "paddle1:b12,paddle2:b11,",
            (
                VENDOR_VALVE,
                STEAM_CONTROLLER_2
                | STEAM_CONTROLLER_2_BT
                | STEAM_PROTEUS_DONGLE
                | STEAM_NEREID_DONGLE,
            ) => {
                "misc1:b11,paddle1:b12,paddle2:b13,paddle3:b14,paddle4:b15,touchpad:b17,\
                 misc2:b16,misc3:b19,misc4:b18,misc5:b21,misc6:b20,"
            }
            (VENDOR_VALVE, product_id) if STEAM_CONTROLLERS.contains(&product_id) => {
                "paddle1:b11,paddle2:b12,"
            }
            (VENDOR_VALVE, STEAM_DECK) => {
                "misc1:b11,paddle1:b12,paddle2:b13,paddle3:b14,paddle4:b15,touchpad:b17,\
                 misc2:b16,misc3:b19,misc4:b18,"
            }
            (VENDOR_HORI, HORI_STEAM | HORI_STEAM_BLUETOOTH) => {
                "paddle1:b13,paddle2:b12,paddle3:b15,paddle4:b14,misc1:b11,misc3:b16,misc4:b17,"
            }
            (VENDOR_AMAZON | VENDOR_AMAZON_BLUETOOTH, LUNA_CONTROLLER) => "misc1:b11,",
            (VENDOR_GOOGLE, STADIA_CONTROLLER) => "misc1:b11,misc2:b12,",
            (VENDOR_NVIDIA, SHIELD_CONTROLLER_V103) => {
                "misc1:b11,touchpad:b12,misc2:b13,misc3:b14,"
            }
            (VENDOR_NVIDIA, SHIELD_CONTROLLER_V104) => "misc1:b11,",
            _ if FLYDIGI_CONTROLLERS.contains(&id) => flydigi_fields(guid.driver_type()),
            (VENDOR_SONY, DS5_EDGE) => {
                "touchpad:b11,misc1:b12,paddle1:b16,paddle2:b15,paddle3:b14,paddle4:b13,"
            }
            _ if kind == GamepadKind::JoyConPair => {
                "misc1:b11,paddle1:b12,paddle2:b13,paddle3:b14,paddle4:b15,"
            }
            _ if kind == GamepadKind::SwitchPro || SWITCH_GAMECUBE_STYLE.contains(&id) => {
                "misc1:b11,"
            }
            _ if XBOX_ELITE_2_BLUETOOTH.contains(&id) => {
                "paddle1:b11,paddle2:b13,paddle3:b12,paddle4:b14,"
            }
            XBOX_SERIES_BLUETOOTH => "misc1:b11,",
            _ if kind == GamepadKind::Ps4 => "touchpad:b11,",
            _ if kind == GamepadKind::Ps5 => "touchpad:b11,misc1:b12,",
            _ => "",
        };
        let fields = format!(
            "{faces}back:b4,dpdown:h0.4,dpleft:h0.8,dpright:h0.2,dpup:h0.1,guide:b5,\
             leftshoulder:b9,leftstick:b7,lefttrigger:a4,leftx:a0,lefty:a1,\
             rightshoulder:b10,rightstick:b8,righttrigger:a5,rightx:a2,righty:a3,start:b6,\
             {others}"
        );
        Self::new("*", &fields, guid)
    }
}

/// The buttons of Flydigi's controllers that others don't have. `model` is
/// `flydigi::Model`.
fn flydigi_fields(model: u8) -> &'static str {
    match model {
        // Vader 5 Pro.
        21.. => {
            "paddle1:b11,paddle2:b12,paddle3:b13,paddle4:b14,misc2:b15,misc3:b16,misc4:b17,\
             misc5:b18,misc6:b19,"
        }
        // The other Vaders, Apex 5 and 6.
        16.. | 4 | 5 => "paddle1:b11,paddle2:b12,paddle3:b13,paddle4:b14,misc2:b15,misc3:b16,",
        _ => "paddle1:b11,paddle2:b12,paddle3:b13,paddle4:b14,",
    }
}

/// The mapping for a controller of Nintendo's that doesn't have all the usual
/// parts. `model` is what the controller says that it is.
fn nintendo_fields(model: u8) -> Option<&'static str> {
    Some(match model {
        // Joy-Cons, held sideways.
        1 => {
            "a:b0,b:b1,guide:b5,leftshoulder:b9,leftstick:b7,leftx:a0,lefty:a1,rightshoulder:b10,\
             start:b6,x:b2,y:b3,paddle2:b13,paddle4:b15,"
        }
        2 => {
            "a:b0,b:b1,guide:b5,leftshoulder:b9,leftstick:b7,leftx:a0,lefty:a1,rightshoulder:b10,\
             start:b6,x:b2,y:b3,paddle1:b12,paddle3:b14,"
        }
        // The second Famicom controller has no start and select.
        8 => {
            "a:b0,b:b1,dpdown:h0.4,dpleft:h0.8,dpright:h0.2,dpup:h0.1,leftshoulder:b9,\
             rightshoulder:b10,"
        }
        // The first one, and those of the NES.
        7 | 9 | 10 => {
            "a:b0,b:b1,back:b4,dpdown:h0.4,dpleft:h0.8,dpright:h0.2,dpup:h0.1,leftshoulder:b9,\
             rightshoulder:b10,start:b6,"
        }
        // SNES.
        11 => {
            "a:b0,b:b1,back:b4,dpdown:h0.4,dpleft:h0.8,dpright:h0.2,dpup:h0.1,leftshoulder:b9,\
             lefttrigger:a4,rightshoulder:b10,righttrigger:a5,start:b6,x:b2,y:b3,\
             hint:!SDL_GAMECONTROLLER_USE_BUTTON_LABELS:=1,"
        }
        // N64.
        12 => {
            "a:b0,b:b1,back:b3,dpdown:h0.4,dpleft:h0.8,dpright:h0.2,dpup:h0.1,guide:b5,\
             leftshoulder:b9,lefttrigger:a4,leftx:a0,lefty:a1,misc1:b11,misc2:b4,\
             rightshoulder:b10,righttrigger:b7,start:b6,x:a5,y:b2,"
        }
        // Genesis.
        13 => {
            "a:b0,b:b1,dpdown:h0.4,dpleft:h0.8,dpright:h0.2,dpup:h0.1,guide:b5,leftshoulder:b9,\
             rightshoulder:b10,righttrigger:a5,start:b6,x:b2,y:b3,misc1:b11,"
        }
        _ => return None,
    })
}

/// The value of a field such as `platform`.
fn field<'a>(fields: &'a str, name: &str) -> Option<&'a str> {
    fields
        .split(',')
        .find_map(|field| field.strip_prefix(name)?.strip_prefix(':'))
}

/// Mappings from before SDL read directional pads as hats have them as buttons
/// in the middle, which shifts those behind. `SDL_FixupHIDAPIMapping`.
fn fix_old_hid_bindings(bindings: &mut [Binding]) {
    let first = bindings.iter().find_map(|binding| match binding.output {
        Output::Button(button) if button >= Button::DpadUp => Some((binding.input, button)),
        _ => None,
    });
    if !first.is_some_and(|(input, button)| input == Input::Button(button as usize)) {
        return;
    }
    for binding in bindings {
        let (Input::Button(number), Output::Button(button)) = (&mut binding.input, binding.output)
        else {
            continue;
        };
        let mask = match button {
            Button::DpadUp => hat::UP,
            Button::DpadDown => hat::DOWN,
            Button::DpadLeft => hat::LEFT,
            Button::DpadRight => hat::RIGHT,
            _ => {
                if button > Button::DpadRight {
                    *number = number.saturating_sub(4);
                }
                continue;
            }
        };
        binding.input = Input::Hat { hat: 0, mask };
    }
}

/// What to do with a mapping that has a `hint` field.
enum Hint {
    /// Take the mapping as it is.
    Keep,
    /// These names of buttons go by what is printed on them, swap them.
    Swap(&'static [(&'static str, &'static str)]),
    /// An option turns the mapping off.
    Skip,
}

/// Reads `[!]NAME[:=default]`. SDL gets hints from the program or the
/// environment. Here it is only the environment.
fn read_hint(hint: &str, variable: impl Fn(&str) -> Option<String>) -> Hint {
    let (hint, is_negated) = match hint.strip_prefix('!') {
        Some(hint) => (hint, true),
        None => (hint, false),
    };
    let (name, default) = hint.split_once(":=").unwrap_or((hint, "0"));
    match name {
        "SDL_GAMECONTROLLER_USE_GAMECUBE_LABELS" | "SDL_GAMECONTROLLER_USE_BUTTON_LABELS"
            if is_negated =>
        {
            Hint::Keep
        }
        "SDL_GAMECONTROLLER_USE_GAMECUBE_LABELS" => Hint::Swap(&[("b", "x"), ("x", "b")]),
        "SDL_GAMECONTROLLER_USE_BUTTON_LABELS" => {
            Hint::Swap(&[("a", "b"), ("b", "a"), ("x", "y"), ("y", "x")])
        }
        _ => {
            let value = match variable(name) {
                Some(value) if !value.is_empty() => {
                    value != "0" && !value.eq_ignore_ascii_case("false")
                }
                _ => default.trim().parse::<i32>().is_ok_and(|value| value != 0),
            };
            if value != is_negated {
                Hint::Keep
            } else {
                Hint::Skip
            }
        }
    }
}

#[derive(Debug)]
struct Entry {
    /// Without the checksum, which is in the fields.
    guid: Guid,
    crc: Option<u16>,
    name: String,
    fields: String,
}

/// The mappings that the program has added.
#[derive(Debug, Default)]
pub(crate) struct MappingDb {
    entries: Vec<Entry>,
    /// For all XInput controllers that have none of their own.
    xinput: Option<Entry>,
}

const DIRECTINPUT: &str = include_str!("mappings/directinput.txt");

/// SDL's mappings for the controllers that the system reads.
#[cfg(not(any(target_os = "linux", target_os = "macos")))]
const KNOWN: &str = DIRECTINPUT;
#[cfg(target_os = "linux")]
const KNOWN: &str = include_str!("mappings/linux.txt");
#[cfg(target_os = "macos")]
const KNOWN: &str = include_str!("mappings/macos.txt");

/// The fields of SDL's mapping for this controller with DirectInput.
pub(crate) fn directinput_fields(ids: (u16, u16)) -> Option<String> {
    let mut db = MappingDb::default();
    for line in DIRECTINPUT.lines() {
        let guid = line.get(..32).and_then(|guid| guid.parse::<Guid>().ok());
        if guid.is_some_and(|guid| (guid.vendor_id(), guid.product_id()) == ids) {
            // They have all been tested.
            let _ = db.add(line);
        }
    }
    // Some models have several. Those with a checksum are for one name only.
    let entry = db.entries.iter().find(|entry| entry.crc.is_none());
    let entry = entry.or(db.entries.first())?;
    let fields = entry.fields.split(',');
    let fields = fields.filter(|field| !field.is_empty() && !field.starts_with("crc:"));
    Some(fields.map(|field| format!("{field},")).collect())
}

impl MappingDb {
    /// Has the mappings that SDL has for this system.
    pub fn with_known() -> Self {
        let mut this = Self::default();
        if cfg!(any(windows, target_os = "linux", target_os = "macos")) {
            for line in KNOWN.lines().filter(|line| !line.starts_with('#')) {
                if let Err(err) = this.add(line) {
                    log::warn!("a built-in mapping is broken: {err}");
                }
            }
        }
        this
    }

    /// Adds a mapping, or replaces the one for the same controller. Returns
    /// whether there was a change. `SDL_AddGamepadMapping`.
    pub fn add(&mut self, mapping: &str) -> Result<bool, Error> {
        let invalid = || Error::InvalidMapping(mapping.to_owned());
        let mut parts = mapping.trim().splitn(3, ',');
        let (Some(guid), Some(name), Some(fields)) = (parts.next(), parts.next(), parts.next())
        else {
            return Err(invalid());
        };
        let is_xinput = guid.eq_ignore_ascii_case("xinput");
        let mut guid: Guid = if is_xinput {
            Guid::default()
        } else {
            // SDL doesn't mind more digits, and has a mapping with some.
            guid.get(..32).unwrap_or(guid).parse()?
        };
        let mut fields = fields.trim().to_owned();

        if let Some(hint) = field(&fields, "hint") {
            match read_hint(hint, |name| std::env::var(name).ok()) {
                Hint::Keep => {}
                Hint::Skip => return Ok(false),
                Hint::Swap(names) => fields = swap(&fields, names),
            }
        }

        // The checksum belongs into the fields.
        let mut crc = field(&fields, "crc").and_then(|crc| u16::from_str_radix(crc, 16).ok());
        if guid.crc() != 0 {
            crc = Some(guid.crc());
            let others = fields.split(',').filter(|field| !field.starts_with("crc:"));
            fields = others
                .filter(|field| !field.is_empty())
                .map(|field| format!("{field},"))
                .chain([format!("crc:{:04x},", guid.crc())])
                .collect();
        }
        guid = guid.with_crc(0);

        let entry = Entry {
            guid,
            crc,
            name: name.to_owned(),
            fields,
        };
        if is_xinput {
            self.xinput = Some(entry);
            return Ok(true);
        }
        let old = self.entries.iter_mut();
        match old
            .into_iter()
            .find(|old| (old.guid, old.crc) == (guid, crc))
        {
            Some(old) => *old = entry,
            None => self.entries.push(entry),
        }
        Ok(true)
    }

    /// Adds the mappings for `platform` from a file such as
    /// `gamecontrollerdb.txt` and returns how many.
    pub fn add_all(&mut self, text: &str, platform: &str) -> usize {
        let lines = text.lines().filter(|line| {
            let name = field(line, "platform");
            !line.trim_start().starts_with('#')
                && name.is_some_and(|name| name.eq_ignore_ascii_case(platform))
        });
        lines
            .filter(|line| match self.add(line) {
                Ok(is_added) => is_added,
                Err(err) => {
                    log::debug!("skipped a gamepad mapping: {err}");
                    false
                }
            })
            .count()
    }

    /// `SDL_PrivateMatchGamepadMappingForGUID`.
    fn find(&self, guid: Guid, match_version: bool, match_crc: bool) -> Option<&Entry> {
        let crc = guid.crc();
        let prepare = |guid: Guid| {
            if match_version {
                guid
            } else {
                guid.without_version()
            }
        };
        let wanted = prepare(guid.with_crc(0));
        let mut best = None;
        for entry in self.entries.iter().filter(|e| prepare(e.guid) == wanted) {
            match entry.crc {
                Some(entry_crc) if entry_crc == crc => return Some(entry),
                Some(_) => {}
                None if crc != 0 && match_crc => {}
                None => best = best.or(Some(entry)),
            }
        }
        best
    }

    /// The mapping for a controller, `SDL_PrivateGetGamepadMappingForGUID`.
    #[cfg(test)]
    pub fn get(&self, guid: Guid) -> Mapping {
        self.get_for(guid, None, None)
    }

    /// The best mapping for a controller. `kind` and `fallback`, which has only
    /// fields, are what its driver says.
    pub fn get_for(
        &self,
        guid: Guid,
        kind: Option<GamepadKind>,
        fallback: Option<&str>,
    ) -> Mapping {
        let entry = [(true, true), (true, false), (false, true), (false, false)]
            .into_iter()
            .find_map(|(match_version, match_crc)| self.find(guid, match_version, match_crc));
        match entry {
            Some(entry) => Mapping::new(&entry.name, &entry.fields, guid),
            None if guid.is_xinput() => match &self.xinput {
                Some(entry) => Mapping::new(&entry.name, &entry.fields, guid),
                None => Mapping::new("*", XINPUT, guid),
            },
            None if guid.is_hid() => Mapping::for_hid(guid, kind),
            None => Mapping {
                is_fallback: true,
                ..Mapping::new("*", fallback.unwrap_or_default(), guid)
            },
        }
    }
}

/// Renames fields and marks the hint as done.
fn swap(fields: &str, names: &[(&str, &str)]) -> String {
    let swapped = fields.split(',').map(|field| match field.split_once(':') {
        Some(("hint", hint)) => format!("hint:!{hint}"),
        Some((name, value)) => {
            let new = names.iter().find(|(old, _)| *old == name);
            format!("{}:{value}", new.map_or(name, |(_, new)| new))
        }
        None => field.to_owned(),
    });
    swapped.collect::<Vec<_>>().join(",")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::hid::Bus;

    fn guid(product_id: u16) -> Guid {
        Guid::new(
            Bus::Usb,
            (VENDOR_8BITDO, product_id, 0x0114),
            "8BitDo",
            "Pad",
            Guid::DRIVER_HID,
        )
    }

    fn input(mapping: &Mapping, button: Button) -> Option<Input> {
        let mut bindings = mapping.bindings.iter();
        bindings
            .find(|binding| binding.output == Output::Button(button))
            .map(|binding| binding.input)
    }

    #[test]
    fn hid_controllers_have_a_mapping() {
        let mapping = MappingDb::default().get(guid(ULTIMATE_2_WIRELESS));
        assert_eq!(mapping.bindings.len(), 25);
        assert_eq!(input(&mapping, Button::South), Some(Input::Button(0)));
        assert_eq!(
            input(&mapping, Button::RightPaddle1),
            Some(Input::Button(12))
        );
        assert_eq!(
            input(&mapping, Button::LeftPaddle1),
            Some(Input::Button(11))
        );
        assert_eq!(
            input(&mapping, Button::RightPaddle2),
            Some(Input::Button(14))
        );
        assert_eq!(
            input(&mapping, Button::LeftPaddle2),
            Some(Input::Button(13))
        );
        assert_eq!(mapping.face_style, None);

        let mapping = MappingDb::default().get(guid(ULTIMATE_2_BT));
        assert_eq!(input(&mapping, Button::South), Some(Input::Button(1)));
        assert_eq!(mapping.face_style, Some(FaceStyle::Bayx));

        let mapping = MappingDb::default().get(guid(ULTIMATE_3));
        assert_eq!(input(&mapping, Button::LeftPaddle1), None);
    }

    #[test]
    fn axes_can_be_halves_and_inverted() {
        let axis = |output, input| match Binding::parse(output, input).unwrap() {
            Binding {
                input: Input::Axis { min, max, .. },
                output:
                    Output::Axis {
                        min: out_min,
                        max: out_max,
                        ..
                    },
            } => ((min, max), (out_min, out_max)),
            other => panic!("{other:?}"),
        };
        let full = (AXIS_MIN, AXIS_MAX);
        assert_eq!(axis("leftx", "a0"), (full, full));
        assert_eq!(axis("leftx", "a0~"), ((AXIS_MAX, AXIS_MIN), full));
        assert_eq!(axis("-leftx", "+a0"), ((0, AXIS_MAX), (0, AXIS_MIN)));
        assert_eq!(axis("lefttrigger", "a5"), (full, (0, AXIS_MAX)));
        assert_eq!(Binding::parse("a", "q1"), None);
        assert_eq!(Binding::parse("a", ""), None);
        assert_eq!(Binding::parse("a", "h0"), None);
        assert_eq!(Binding::parse("platform", "Windows"), None);
        assert_eq!(Binding::parse("é", "é"), None);
    }

    #[test]
    fn the_closest_mapping_wins() {
        let mut db = MappingDb::default();
        let exact = guid(ULTIMATE_2_WIRELESS);
        let other_version = Guid::new(
            Bus::Usb,
            (VENDOR_8BITDO, ULTIMATE_2_WIRELESS, 1),
            "",
            "",
            Guid::DRIVER_HID,
        );
        assert!(db.add(&format!("{other_version},Old,a:b7,")).unwrap());
        assert_eq!(db.get(exact).name, "Old");
        assert!(db.add(&format!("{},Any,a:b8", exact.with_crc(0))).unwrap());
        assert_eq!(db.get(exact).name, "Any");
        assert!(db.add(&format!("{exact},Exact,a:b9,")).unwrap());
        assert_eq!(db.get(exact).name, "Exact");
        assert!(db.get(exact).fields.contains("crc:"));
        // The same controller with another name for itself.
        assert_eq!(db.get(exact.with_crc(77)).name, "Any");
        // A second one replaces the first.
        assert!(db.add(&format!("{exact},Again,a:b9,")).unwrap());
        assert_eq!(db.get(exact).name, "Again");
        assert_eq!(db.entries.len(), 3);
    }

    #[test]
    fn labels_become_positions() {
        let mut db = MappingDb::default();
        let id = guid(ULTIMATE_2_WIRELESS);
        let hint = "hint:SDL_GAMECONTROLLER_USE_BUTTON_LABELS:=1";
        db.add(&format!("{id},Pad,a:b0,b:b1,x:b2,y:b3,{hint},"))
            .unwrap();
        let mapping = db.get(id);
        assert_eq!(input(&mapping, Button::East), Some(Input::Button(0)));
        assert_eq!(input(&mapping, Button::North), Some(Input::Button(2)));
        assert_eq!(mapping.face_style, Some(FaceStyle::Bayx));
    }

    #[test]
    fn known_mappings_are_complete() {
        let lines = KNOWN.lines().filter(|line| !line.starts_with('#'));
        let mut db = MappingDb::default();
        for line in lines {
            db.add(line).unwrap();
        }
        assert!(db.entries.len() > 130, "{}", db.entries.len());
        for entry in &db.entries {
            let mapping = db.get(entry.guid.with_crc(entry.crc.unwrap_or(0)));
            assert!(!mapping.bindings.is_empty(), "{entry:?}");
        }
    }

    #[test]
    fn hints_can_turn_mappings_off() {
        let keeps = |hint, value: Option<&str>| {
            let hint = read_hint(hint, |_| value.map(str::to_owned));
            matches!(hint, Hint::Keep)
        };
        assert!(keeps("X:=1", None));
        assert!(!keeps("X:=0", None));
        assert!(!keeps("X", None));
        assert!(keeps("!X:=0", None));
        assert!(keeps("X:=0", Some("1")));
        assert!(!keeps("X:=1", Some("false")));
    }

    #[test]
    fn files_have_mappings_for_several_platforms() {
        let mut db = MappingDb::default();
        let id = guid(ULTIMATE_3);
        let text = format!(
            "# Comment, platform:Windows\n\n{id},One,a:b1,platform:Windows,\n\
             {id},Two,a:b2,platform:Linux,\nbroken,platform:Windows,\n"
        );
        assert_eq!(db.add_all(&text, "Windows"), 1);
        assert_eq!(db.get(id).name, "One");
        assert!(db.add("nonsense").is_err());
    }

    #[test]
    fn old_hid_mappings_still_work() {
        let id = guid(ULTIMATE_3);
        let fields = "a:b0,dpup:b11,dpdown:b12,dpleft:b13,dpright:b14,misc1:b15,";
        let mapping = Mapping::new("Old", fields, id);
        let up = Input::Hat {
            hat: 0,
            mask: hat::UP,
        };
        assert_eq!(input(&mapping, Button::DpadUp), Some(up));
        assert_eq!(input(&mapping, Button::Misc1), Some(Input::Button(11)));
        assert_eq!(input(&mapping, Button::South), Some(Input::Button(0)));
    }
}
