//! Controllers that Linux reads itself, translated from SDL's
//! `SDL_sysjoystick.c` for Linux.
//!
//! Linux has events instead of reports. `hid::evdev` makes a report of each,
//! so that these controllers can be treated as all others, and has made-up
//! feature reports for what else there is to ask.

#![cfg_attr(not(target_os = "linux"), allow(dead_code))]

use std::io;
use std::time::Duration;

use super::{Driver, Start};
use crate::hid::{HidDevice, HidInfo};
use crate::ids::*;
use crate::joystick::{Joystick, hat};
use crate::types::Sensor;

/// Where the event is from, its type and code as `u16` and its value as `i32`.
pub(crate) const REPORT_LENGTH: usize = 9;
pub(crate) const STREAM_MAIN: u8 = 0;
/// The motion sensors, which Linux has as a device of their own.
pub(crate) const STREAM_SENSORS: u8 = 1;

/// Bits for the buttons that there are.
pub(crate) const FEATURE_KEYS: u8 = 1;
/// Bits for the kinds of force feedback.
pub(crate) const FEATURE_EFFECTS: u8 = 2;
/// [`AXIS_LENGTH`] bytes for each axis: 1 if there is one, then its value,
/// minimum, maximum, fuzz, flat and resolution as `i32`.
pub(crate) const FEATURE_AXES: u8 = 3;
/// The same for the motion sensors. Fails if there are none.
pub(crate) const FEATURE_SENSOR_AXES: u8 = 4;
/// Bits for the buttons that are down.
pub(crate) const FEATURE_PRESSED: u8 = 5;
/// The name of the kernel's driver.
pub(crate) const FEATURE_DRIVER: u8 = 6;
/// To send: whether the motion sensors are wanted.
pub(crate) const FEATURE_SENSORS_ON: u8 = 7;

pub(crate) const KEY_COUNT: usize = 0x300;
pub(crate) const KEYS_LENGTH: usize = KEY_COUNT / 8;
pub(crate) const EFFECTS_LENGTH: usize = 0x80 / 8;
pub(crate) const AXIS_COUNT: usize = 0x40;
pub(crate) const AXIS_LENGTH: usize = 25;
pub(crate) const AXES_LENGTH: usize = AXIS_COUNT * AXIS_LENGTH;

/// Codes from Linux's `input-event-codes.h`.
pub(crate) mod code {
    pub const EV_SYN: u16 = 0x00;
    pub const EV_KEY: u16 = 0x01;
    pub const EV_ABS: u16 = 0x03;
    pub const EV_MSC: u16 = 0x04;
    pub const EV_FF: u16 = 0x15;
    pub const SYN_REPORT: u16 = 0;
    pub const SYN_DROPPED: u16 = 3;
    pub const MSC_TIMESTAMP: u16 = 5;

    pub const KEY_RECORD: u16 = 0xa7;
    pub const BTN_JOYSTICK: u16 = 0x120;
    pub const BTN_SOUTH: u16 = 0x130;
    pub const BTN_EAST: u16 = 0x131;
    /// Also `BTN_X`, which Xbox controllers have on the left.
    pub const BTN_NORTH: u16 = 0x133;
    /// Also `BTN_Y`.
    pub const BTN_WEST: u16 = 0x134;
    pub const BTN_TL: u16 = 0x136;
    pub const BTN_TR: u16 = 0x137;
    pub const BTN_TL2: u16 = 0x138;
    pub const BTN_TR2: u16 = 0x139;
    pub const BTN_SELECT: u16 = 0x13a;
    pub const BTN_START: u16 = 0x13b;
    pub const BTN_MODE: u16 = 0x13c;
    pub const BTN_THUMBL: u16 = 0x13d;
    pub const BTN_THUMBR: u16 = 0x13e;
    pub const BTN_DPAD_UP: u16 = 0x220;
    pub const BTN_DPAD_DOWN: u16 = 0x221;
    pub const BTN_DPAD_LEFT: u16 = 0x222;
    pub const BTN_DPAD_RIGHT: u16 = 0x223;
    pub const BTN_GRIPL: u16 = 0x224;
    pub const BTN_GRIPR: u16 = 0x225;
    pub const BTN_GRIPL2: u16 = 0x226;
    pub const BTN_GRIPR2: u16 = 0x227;
    /// The first of 40.
    pub const BTN_TRIGGER_HAPPY: u16 = 0x2c0;

    pub const ABS_X: u16 = 0x00;
    pub const ABS_Y: u16 = 0x01;
    pub const ABS_Z: u16 = 0x02;
    pub const ABS_RX: u16 = 0x03;
    pub const ABS_RY: u16 = 0x04;
    pub const ABS_RZ: u16 = 0x05;
    pub const ABS_THROTTLE: u16 = 0x06;
    pub const ABS_RUDDER: u16 = 0x07;
    pub const ABS_WHEEL: u16 = 0x08;
    pub const ABS_GAS: u16 = 0x09;
    pub const ABS_BRAKE: u16 = 0x0a;
    pub const ABS_HAT0X: u16 = 0x10;
    pub const ABS_HAT0Y: u16 = 0x11;
    pub const ABS_HAT1X: u16 = 0x12;
    pub const ABS_HAT1Y: u16 = 0x13;
    pub const ABS_HAT2X: u16 = 0x14;
    pub const ABS_HAT2Y: u16 = 0x15;
    pub const ABS_HAT3Y: u16 = 0x17;

    pub const FF_RUMBLE: u16 = 0x50;
    pub const FF_SINE: u16 = 0x5a;
}
use code::*;

const GRAVITY: f32 = 9.80665;

pub(crate) fn has_bit(bits: &[u8], number: u16) -> bool {
    let byte = bits.get(usize::from(number / 8));
    byte.is_some_and(|byte| byte & 1 << (number % 8) != 0)
}

/// What Linux tells about an axis, `struct input_absinfo`.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) struct AxisInfo {
    pub value: i32,
    pub min: i32,
    pub max: i32,
    pub fuzz: i32,
    pub flat: i32,
    pub resolution: i32,
}

impl AxisInfo {
    /// Reads one part of [`FEATURE_AXES`].
    fn from_bytes(data: &[u8]) -> Option<Self> {
        let (&is_there, rest) = data.split_first()?;
        let mut numbers = rest
            .as_chunks()
            .0
            .iter()
            .map(|&bytes| i32::from_le_bytes(bytes));
        let mut next = || numbers.next().unwrap_or(0);
        (is_there != 0).then(|| Self {
            value: next(),
            min: next(),
            max: next(),
            fuzz: next(),
            flat: next(),
            resolution: next(),
        })
    }

    #[cfg(any(target_os = "linux", test))]
    pub(crate) fn to_bytes(self) -> [u8; AXIS_LENGTH] {
        let numbers = [
            self.value,
            self.min,
            self.max,
            self.fuzz,
            self.flat,
            self.resolution,
        ];
        let mut data = [0; AXIS_LENGTH];
        data[0] = 1;
        for (bytes, number) in data[1..].chunks_mut(4).zip(numbers) {
            bytes.copy_from_slice(&number.to_le_bytes());
        }
        data
    }

    /// `AxisCorrect`.
    fn scale(&self, value: i32) -> i16 {
        const MIN: f32 = i16::MIN as f32;
        const MAX: f32 = i16::MAX as f32;
        if self.min == self.max {
            return value.clamp(i16::MIN.into(), i16::MAX.into()) as i16;
        }
        let length = (i64::from(self.max) - i64::from(self.min)) as f32;
        let distance = (i64::from(value) - i64::from(self.min)) as f32;
        // The conversion keeps it in the range.
        (distance * ((MAX - MIN) / length) + MIN + 0.5).floor() as i16
    }

    /// Whether this has only the ends and the center.
    fn is_digital(&self) -> bool {
        (self.min, self.max) == (-1, 1)
    }

    fn is_exact(&self) -> bool {
        (self.fuzz, self.flat, self.resolution) == (0, 0, 0)
    }
}

type Axes = [Option<AxisInfo>; AXIS_COUNT];

fn read_axes(device: &dyn HidDevice, feature: u8) -> io::Result<Axes> {
    let mut data = vec![0; 1 + AXES_LENGTH];
    data[0] = feature;
    device.feature_report(&mut data)?;
    let mut axes = [None; AXIS_COUNT];
    for (axis, data) in axes.iter_mut().zip(data[1..].chunks(AXIS_LENGTH)) {
        *axis = AxisInfo::from_bytes(data);
    }
    Ok(axes)
}

fn read_bits<const LENGTH: usize>(device: &dyn HidDevice, feature: u8) -> io::Result<[u8; LENGTH]> {
    let mut data = vec![0; 1 + LENGTH];
    data[0] = feature;
    device.feature_report(&mut data)?;
    let mut bits = [0; LENGTH];
    bits.copy_from_slice(&data[1..]);
    Ok(bits)
}

/// A directional pad, which Linux has as two axes.
#[derive(Clone, Copy, Debug)]
struct Hat {
    index: usize,
    /// The lowest and the highest value of each axis so far.
    limits: [(i32, i32); 2],
    /// -1, 0 or 1 for each axis.
    position: [i32; 2],
}

impl Hat {
    /// `GuessIfAxesAreDigitalHat`.
    fn new(index: usize, axes: [Option<AxisInfo>; 2]) -> Option<Self> {
        let mut known = axes.iter().flatten().peekable();
        known.peek()?;
        let is_hat = known.clone().all(AxisInfo::is_digital) || known.all(AxisInfo::is_exact);
        is_hat.then(|| Self {
            index,
            limits: axes.map(|axis| axis.map_or((-1, 1), |axis| (axis.min, axis.max))),
            position: [0; 2],
        })
    }

    /// `HandleHat`. The first third of the way doesn't count, in case that it
    /// is a stick after all.
    fn send(&mut self, joystick: &mut Joystick, axis: usize, value: i32) {
        let (min, max) = &mut self.limits[axis];
        let position = if value < 0 && (value <= *min || value < *min / 3) {
            *min = value.min(*min);
            -1
        } else if value > 0 && (value >= *max || value > *max / 3) {
            *max = value.max(*max);
            1
        } else {
            0
        };
        self.position[axis] = position;
        let [x, y] = self.position;
        let direction = |is_there: bool, direction: u8| if is_there { direction } else { 0 };
        let hat = direction(x < 0, hat::LEFT)
            | direction(x > 0, hat::RIGHT)
            | direction(y < 0, hat::UP)
            | direction(y > 0, hat::DOWN);
        joystick.send_hat(self.index, hat);
    }
}

/// The joystick's parts and which of Linux's codes they are.
struct Parts {
    /// The number of each button.
    buttons: Vec<Option<usize>>,
    /// The number of each axis that is no part of a hat.
    axes: [Option<(usize, AxisInfo)>; AXIS_COUNT],
    hats: [Option<Hat>; 4],
}

impl Parts {
    /// `ConfigJoystick`.
    fn new(keys: &[u8; KEYS_LENGTH], infos: &Axes) -> Self {
        let mut buttons = vec![None; KEY_COUNT];
        // SDL leaves out the last code.
        let codes = (BTN_JOYSTICK..KEY_COUNT as u16 - 1).chain(0..BTN_JOYSTICK);
        for (number, code) in codes.filter(|&code| has_bit(keys, code)).enumerate() {
            buttons[usize::from(code)] = Some(number);
        }
        let mut hats = [None; 4];
        let mut count = 0;
        for (number, hat) in hats.iter_mut().enumerate() {
            let first = usize::from(ABS_HAT0X) + 2 * number;
            *hat = Hat::new(count, [infos[first], infos[first + 1]]);
            count += usize::from(hat.is_some());
        }
        let mut this = Self {
            buttons,
            axes: [None; AXIS_COUNT],
            hats,
        };
        let mut count = 0;
        // Here too SDL leaves out the last one.
        for code in 0..AXIS_COUNT - 1 {
            if let Some(info) = infos[code]
                && this.hat(code as u16).is_none()
            {
                this.axes[code] = Some((count, info));
                count += 1;
            }
        }
        this
    }

    /// The hat that an axis belongs to, and which of its axes it is.
    fn hat(&mut self, code: u16) -> Option<(&mut Hat, usize)> {
        if !(ABS_HAT0X..=ABS_HAT3Y).contains(&code) {
            return None;
        }
        let index = usize::from(code - ABS_HAT0X);
        Some((self.hats[index / 2].as_mut()?, index % 2))
    }

    fn joystick(&self) -> Joystick {
        Joystick::new_generic(
            self.axes.iter().flatten().count(),
            self.buttons.iter().flatten().count(),
            self.hats.iter().flatten().count(),
        )
    }

    fn send_button(&self, joystick: &mut Joystick, code: u16, is_down: bool) {
        if let Some(&Some(button)) = self.buttons.get(usize::from(code)) {
            joystick.send_button(button, is_down);
        }
    }

    fn send_axis(&mut self, joystick: &mut Joystick, code: u16, value: i32) {
        if let Some((hat, axis)) = self.hat(code) {
            hat.send(joystick, axis, value);
        } else if let Some(&Some((axis, info))) = self.axes.get(usize::from(code)) {
            joystick.send_axis(axis, info.scale(value));
        }
    }

    /// A mapping by what the codes mean, `LINUX_JoystickGetGamepadMapping`.
    /// `None` for joysticks that are no gamepads.
    fn mapping(&self, vendor_id: u16, driver: &str) -> Option<String> {
        let button = |code: u16| self.buttons[usize::from(code)].map(|number| format!("b{number}"));
        let axis = |code: u16| self.axes[usize::from(code)].map(|(number, _)| format!("a{number}"));
        let hat = |index: usize, direction: u8| {
            self.hats[index].map(|hat| format!("h{}.{direction}", hat.index))
        };
        button(BTN_SOUTH)?;

        let mut fields = String::new();
        let mut add = |name: &str, input: Option<String>| {
            if let Some(input) = input {
                fields += &format!("{name}:{input},");
            }
        };
        add("a", button(BTN_SOUTH));
        add("b", button(BTN_EAST));
        let (x, y) = if vendor_id == VENDOR_SONY {
            (BTN_WEST, BTN_NORTH)
        } else {
            (BTN_NORTH, BTN_WEST)
        };
        add("x", button(x));
        add("y", button(y));
        add("back", button(BTN_SELECT));
        add("guide", button(BTN_MODE));
        add("start", button(BTN_START));
        add("leftstick", button(BTN_THUMBL));
        add("rightstick", button(BTN_THUMBR));

        // As in SDL, a hat takes the place of both.
        let pair = |first: Option<String>, second: Option<String>, index: usize| {
            if (first.is_none() || second.is_none()) && self.hats[index].is_some() {
                (hat(index, hat::DOWN), hat(index, hat::RIGHT))
            } else {
                (first, second)
            }
        };
        let (left, right) = pair(button(BTN_TL), button(BTN_TR), 1);
        add("leftshoulder", left.or_else(|| axis(ABS_HAT1Y)));
        add("rightshoulder", right.or_else(|| axis(ABS_HAT1X)));

        // The kernel's specification, then Android's, then older controllers.
        let first_axis = |codes: [u16; 3]| codes.into_iter().find_map(axis);
        let (left, right) = pair(
            first_axis([ABS_HAT2Y, ABS_BRAKE, ABS_Z]),
            first_axis([ABS_HAT2X, ABS_GAS, ABS_RZ]),
            2,
        );
        add("lefttrigger", left.or_else(|| button(BTN_TL2)));
        add("righttrigger", right.or_else(|| button(BTN_TR2)));

        let dpad = [BTN_DPAD_UP, BTN_DPAD_DOWN, BTN_DPAD_LEFT, BTN_DPAD_RIGHT];
        let happy = [2, 3, 0, 1].map(|number| BTN_TRIGGER_HAPPY + number);
        let has_all = |codes: [u16; 4]| codes.iter().all(|&code| button(code).is_some());
        let directions = if has_all(dpad) {
            dpad.map(button)
        } else if self.hats[0].is_some() {
            [hat::UP, hat::DOWN, hat::LEFT, hat::RIGHT].map(|direction| hat(0, direction))
        } else if let (Some(x), Some(y)) = (axis(ABS_HAT0X), axis(ABS_HAT0Y)) {
            // SDL forgets the signs, so that it has all of them pressed.
            [("-", &y), ("+", &y), ("-", &x), ("+", &x)]
                .map(|(sign, axis)| Some(format!("{sign}{axis}")))
        } else if driver == "xpad" && has_all(happy) {
            happy.map(button)
        } else {
            dpad.map(button)
        };
        for (name, input) in ["dpup", "dpdown", "dpleft", "dpright"]
            .into_iter()
            .zip(directions)
        {
            add(name, input);
        }

        if let (Some(x), Some(y)) = (axis(ABS_X), axis(ABS_Y)) {
            add("leftx", Some(x));
            add("lefty", Some(y));
        }
        let right = [(ABS_RX, ABS_RY), (ABS_Z, ABS_RZ)];
        let mut right = right.into_iter().map(|(x, y)| axis(x).zip(axis(y)));
        if let Some((x, y)) = right.find_map(|axes| axes) {
            add("rightx", Some(x));
            add("righty", Some(y));
        }

        let grips = [BTN_GRIPR, BTN_GRIPL, BTN_GRIPR2, BTN_GRIPL2];
        // Older drivers have the paddles of Xbox Elite controllers here.
        let happy = [4, 6, 5, 7].map(|number| BTN_TRIGGER_HAPPY + number);
        let is_elite = vendor_id == VENDOR_MICROSOFT && !has_all(grips) && has_all(happy);
        let paddles = if is_elite { happy } else { grips };
        for (number, code) in paddles.into_iter().enumerate() {
            add(&format!("paddle{}", number + 1), button(code));
        }
        // The Share button of Xbox Series controllers.
        add("misc1", button(KEY_RECORD));
        Some(fields)
    }
}

/// The accelerometer and the gyroscope.
struct Motion {
    is_nintendo: bool,
    has_accelerometer: bool,
    has_gyroscope: bool,
    /// What 1 g and 1 °/s are, in the order of the axes' codes.
    scales: [f32; 6],
    values: [i32; 6],
    is_recovering: bool,
    last_tick: i32,
    time: Duration,
}

impl Motion {
    fn new(info: &HidInfo, axes: &Axes) -> Self {
        let has_three = |first: u16| {
            let first = usize::from(first);
            axes[first..first + 3].iter().all(Option::is_some)
        };
        Self {
            is_nintendo: info.vendor_id == VENDOR_NINTENDO,
            has_accelerometer: has_three(ABS_X),
            has_gyroscope: has_three(ABS_RX),
            // SDL divides by 0 if the driver doesn't say it.
            scales: std::array::from_fn(|code| {
                axes[code].map_or(1.0, |axis| axis.resolution.max(1) as f32)
            }),
            values: [0; 6],
            is_recovering: false,
            last_tick: 0,
            time: Duration::ZERO,
        }
    }

    fn poll(&mut self, device: &dyn HidDevice) {
        if let Ok(axes) = read_axes(device, FEATURE_SENSOR_AXES) {
            for (value, axis) in self.values.iter_mut().zip(axes) {
                *value = axis.map_or(0, |axis| axis.value);
            }
        }
    }

    fn send(&self, joystick: &mut Joystick) {
        let axes = |first: usize, unit: f32| {
            let [x, y, z] = [first, first + 1, first + 2]
                .map(|axis| self.values[axis] as f32 * unit / self.scales[axis]);
            // The kernel's driver has another order there.
            if self.is_nintendo {
                [-y, z, -x]
            } else {
                [x, y, z]
            }
        };
        if self.has_gyroscope {
            let data = axes(3, 1f32.to_radians());
            joystick.send_sensor(Sensor::Gyroscope, self.time, data);
        }
        if self.has_accelerometer {
            joystick.send_sensor(Sensor::Accelerometer, self.time, axes(0, GRAVITY));
        }
    }

    fn handle_event(
        &mut self,
        device: &dyn HidDevice,
        joystick: &mut Joystick,
        (kind, code, value): (u16, u16, i32),
    ) {
        match (kind, code) {
            (EV_SYN, SYN_REPORT) => {
                if std::mem::take(&mut self.is_recovering) {
                    self.poll(device);
                }
                self.send(joystick);
            }
            _ if self.is_recovering => {}
            (EV_SYN, SYN_DROPPED) => self.is_recovering = true,
            (EV_ABS, ABS_X..=ABS_RZ) => self.values[usize::from(code)] = value,
            (EV_MSC, MSC_TIMESTAMP) => {
                // Microseconds, which start again at 0.
                let passed = value.wrapping_sub(self.last_tick) as u32;
                self.time += Duration::from_micros(passed.into());
                self.last_tick = value;
            }
            _ => {}
        }
    }
}

struct Evdev {
    parts: Parts,
    can_rumble: bool,
    motion: Option<Motion>,
    /// Whether the state hasn't been read yet, only changes come as events.
    is_fresh: bool,
    /// Whether Linux had no room for more events, so that some are missing.
    is_recovering: bool,
}

pub(super) fn start(info: &HidInfo, device: &dyn HidDevice) -> Option<Start> {
    let parts = read_bits(device, FEATURE_KEYS)
        .and_then(|keys| Ok(Parts::new(&keys, &read_axes(device, FEATURE_AXES)?)));
    let parts = match parts {
        Ok(parts) => parts,
        Err(err) => {
            log::warn!("could not ask for the parts of {info:?}: {err}");
            return None;
        }
    };
    let effects = read_bits::<EFFECTS_LENGTH>(device, FEATURE_EFFECTS).unwrap_or_default();
    let mut driver = [0; 32];
    driver[0] = FEATURE_DRIVER;
    let length = device.feature_report(&mut driver).unwrap_or(1).max(1);
    let driver = String::from_utf8_lossy(&driver[1..length]);
    let mapping = parts.mapping(info.vendor_id, &driver);
    let motion = read_axes(device, FEATURE_SENSOR_AXES).ok();
    let motion = motion.map(|axes| Motion::new(info, &axes));
    Some(Start {
        driver: Box::new(Evdev {
            parts,
            can_rumble: has_bit(&effects, FF_RUMBLE) || has_bit(&effects, FF_SINE),
            motion: motion.filter(|motion| motion.has_accelerometer || motion.has_gyroscope),
            is_fresh: true,
            is_recovering: false,
        }),
        name: None,
        serial: None,
        kind: None,
        ids: None,
        guid_type: 0,
        guid_version: None,
        mapping,
    })
}

impl Evdev {
    /// `PollAllValues`.
    fn poll(&mut self, device: &dyn HidDevice, joystick: &mut Joystick) {
        if let Ok(axes) = read_axes(device, FEATURE_AXES) {
            for (code, axis) in axes.into_iter().enumerate() {
                if let Some(axis) = axis {
                    self.parts.send_axis(joystick, code as u16, axis.value);
                }
            }
        }
        if let Ok(pressed) = read_bits::<KEYS_LENGTH>(device, FEATURE_PRESSED) {
            for code in 0..KEY_COUNT as u16 {
                let is_down = has_bit(&pressed, code);
                self.parts.send_button(joystick, code, is_down);
            }
        }
    }

    fn handle_event(
        &mut self,
        device: &dyn HidDevice,
        joystick: &mut Joystick,
        (kind, code, value): (u16, u16, i32),
    ) {
        match (kind, code) {
            (EV_SYN, SYN_REPORT) => {
                if std::mem::take(&mut self.is_recovering) {
                    self.poll(device, joystick);
                }
            }
            _ if self.is_recovering => {}
            (EV_SYN, SYN_DROPPED) => self.is_recovering = true,
            (EV_KEY, _) => self.parts.send_button(joystick, code, value != 0),
            (EV_ABS, _) => self.parts.send_axis(joystick, code, value),
            _ => {}
        }
    }
}

impl Driver for Evdev {
    fn joystick(&self) -> Joystick {
        let mut joystick = self.parts.joystick();
        if let Some(motion) = &self.motion {
            // Linux doesn't tell how often they are read.
            if motion.has_gyroscope {
                joystick.add_sensor(Sensor::Gyroscope, 0.0);
            }
            if motion.has_accelerometer {
                joystick.add_sensor(Sensor::Accelerometer, 0.0);
            }
        }
        joystick
    }

    fn update(
        &mut self,
        device: &dyn HidDevice,
        joystick: &mut Joystick,
        _: Duration,
    ) -> io::Result<()> {
        if std::mem::take(&mut self.is_fresh) {
            self.poll(device, joystick);
        }
        let mut report = [0; REPORT_LENGTH];
        while device.read(&mut report, Duration::ZERO)? == REPORT_LENGTH {
            let [stream, a, b, c, d, value @ ..] = report;
            let kind = u16::from_le_bytes([a, b]);
            let code = u16::from_le_bytes([c, d]);
            let event = (kind, code, i32::from_le_bytes(value));
            if stream == STREAM_MAIN {
                self.handle_event(device, joystick, event);
            } else if let Some(motion) = &mut self.motion {
                motion.handle_event(device, joystick, event);
            }
        }
        Ok(())
    }

    fn set_sensors_enabled(&mut self, device: &dyn HidDevice, is_enabled: bool) -> io::Result<()> {
        device.send_feature_report(&[FEATURE_SENSORS_ON, is_enabled.into()])?;
        if let Some(motion) = &mut self.motion {
            motion.is_recovering = false;
            if is_enabled {
                motion.poll(device);
            }
        }
        Ok(())
    }

    fn can_rumble(&self) -> bool {
        self.can_rumble
    }

    /// The number 0 and the strengths.
    fn rumble(&mut self, low: u16, high: u16) -> Option<Vec<u8>> {
        let ([a, b], [c, d]) = (low.to_le_bytes(), high.to_le_bytes());
        self.can_rumble.then(|| vec![0, a, b, c, d])
    }
}
