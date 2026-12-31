//! Controllers for the PlayStation 4 and 5, translated from SDL's
//! `SDL_hidapi_ps4.c` and `SDL_hidapi_ps5.c`, which have much in common.
//!
//! Over Bluetooth, Sony's controllers start with short reports that have only
//! buttons and axes. As in SDL they are told to send everything. This lasts
//! until they are turned off, and other programs that only know the short
//! reports can't read them meanwhile.

use std::io;
use std::thread;
use std::time::Duration;

use super::{Driver, Start, can_ask_for_playstation, hat_from_clock, known_kind};
use crate::hid::{Bus, HidDevice, HidInfo};
use crate::ids::*;
use crate::joystick::Joystick;
use crate::types::{Axis, Battery, Button, GamepadKind, PowerState, Sensor};

const TOUCHPAD: usize = 11;
/// The buttons of a DualSense from 11 on: the touchpad, the microphone, the
/// function buttons and the paddles.
const PS5_BUTTONS: [(u8, usize); 7] = [
    (0x01, Button::Guide as usize),
    (0x02, TOUCHPAD),
    (0x04, 12),
    (0x10, 13),
    (0x20, 14),
    (0x40, 15),
    (0x80, 16),
];

const REPORT_STATE: u8 = 0x01;
const PS4_BLUETOOTH_STATES: std::ops::RangeInclusive<u8> = 0x11..=0x19;
const PS4_EFFECTS: u8 = 0x05;
const PS4_BLUETOOTH_EFFECTS: u8 = 0x11;
const PS5_BLUETOOTH_STATE: u8 = 0x31;
const PS5_EFFECTS: u8 = 0x02;
const PS5_BLUETOOTH_EFFECTS: u8 = 0x31;

const FEATURE_CAPABILITIES: u8 = 0x03;
const PS4_FEATURE_CALIBRATION: u8 = 0x02;
const PS4_FEATURE_CALIBRATION_BLUETOOTH: u8 = 0x05;
const PS4_FEATURE_SERIAL: u8 = 0x12;
const PS5_FEATURE_CALIBRATION: u8 = 0x05;
const PS5_FEATURE_SERIAL: u8 = 0x09;
const PS5_FEATURE_FIRMWARE: u8 = 0x20;

/// Which effects a report for a PS4 controller changes.
const PS4_RUMBLE: u8 = 1;
const PS4_LIGHT: u8 = 2;
const PS4_BLINK: u8 = 4;

/// The same for a PS5 controller. These are SDL's, not the controller's.
const PS5_RUMBLE_START: u8 = 1;
const PS5_LIGHT_RESET: u8 = 2;
const PS5_LIGHT: u8 = 4;
const PS5_PLAYER_LIGHTS: u8 = 8;

/// The interval of a PS4 controller's reports in milliseconds.
const PS4_REPORT_INTERVAL: u8 = 4;
const SILENCE: Duration = Duration::from_millis(500);
/// How long the animation at the start of a Bluetooth connection takes, by the
/// controller's clock.
const PS5_ANIMATION_END: u32 = 10_200_000;
const GRAVITY: f32 = 9.80665;

/// The longest reports that are read.
const REPORT_LENGTH: usize = 128;
const FEATURE_LENGTH: usize = 64;

/// The colors of the first players, as in Linux. The last three are brighter
/// on a PS5 controller.
const PS4_COLORS: [[u8; 3]; 7] = [
    [0x00, 0x00, 0x40],
    [0x40, 0x00, 0x00],
    [0x00, 0x40, 0x00],
    [0x20, 0x00, 0x20],
    [0x02, 0x01, 0x00],
    [0x00, 0x01, 0x01],
    [0x01, 0x01, 0x01],
];
const PS5_COLORS: [[u8; 3]; 7] = [
    [0x00, 0x00, 0x40],
    [0x40, 0x00, 0x00],
    [0x00, 0x40, 0x00],
    [0x20, 0x00, 0x20],
    [0x20, 0x10, 0x00],
    [0x00, 0x10, 0x10],
    [0x10, 0x10, 0x10],
];
const PLAYER_LIGHTS: [u8; 7] = [0x04, 0x0a, 0x15, 0x1b, 0x1f, 0x11, 0x0e];

/// Is for the PlayStation 5, but has other reports.
const BACKBONE_ONE_PS5_V2: (u16, u16) = (0x358a, 0x0304);

fn ids(info: &HidInfo) -> (u16, u16) {
    (info.vendor_id, info.product_id)
}

pub(super) fn is_supported(info: &HidInfo) -> bool {
    match known_kind(info) {
        Some(GamepadKind::Ps4) => true,
        Some(GamepadKind::Ps5) => ids(info) != BACKBONE_ONE_PS5_V2,
        Some(_) => false,
        None => can_ask_for_playstation(info),
    }
}

/// How to tell whether there is a controller at a dongle.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Dongle {
    /// This is none.
    No,
    /// Reports without a controller are marked.
    Marked,
    /// Reports without a controller are always the same.
    Frozen,
}

/// What a guitar has.
#[derive(Clone, Copy, Debug, Default)]
struct Guitar {
    has_selector: bool,
    has_tilt: bool,
    has_whammy: bool,
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct Calibration {
    bias: f32,
    scale: f32,
}

/// Whether the light can be set. A DualSense is busy with an animation after
/// it has been connected.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum LightState {
    Unknown,
    Waiting,
    Ready,
}

struct PlayStation {
    is_ps5: bool,
    is_sony: bool,
    is_bluetooth: bool,
    dongle: Dongle,
    is_connected: bool,
    is_dualsense_edge: bool,
    is_strikepad: bool,

    has_sensors: bool,
    has_light: bool,
    has_rumble: bool,
    has_player_lights: bool,
    has_touchpad: bool,
    /// Whether it may be sent anything at all.
    has_effects: bool,
    guitar: Guitar,
    /// Whether reports are laid out as those of other companies' PS5
    /// controllers.
    has_other_layout: bool,
    /// Whether a DualSense has the newer way to rumble.
    has_new_rumble: bool,

    /// Whether the controller sends everything.
    is_enhanced: bool,
    /// How many units of the gyroscope are one degree per second.
    gyroscope_units: f32,
    accelerometer_units: f32,
    calibration: [Calibration; 6],
    last_tick: u32,
    ticks: u64,

    /// When the last report has come.
    last_report: Option<Duration>,
    /// The part of the last report that changes when a dongle has a controller.
    last_clock: Option<[u8; 4]>,
    good_checksums: u16,
    player: usize,
    rumble: [u8; 2],
    /// The color of the light, if it isn't the player's.
    light: Option<[u8; 3]>,
    light_state: LightState,
    outbox: Vec<Vec<u8>>,
}

fn read_feature<'a>(device: &dyn HidDevice, id: u8, data: &'a mut [u8]) -> &'a [u8] {
    data.fill(0);
    data[0] = id;
    match device.feature_report(data) {
        Ok(size) => &data[..size],
        Err(_) => &[],
    }
}

/// The Bluetooth address from a report that has it with the last byte first.
fn address(report: &[u8]) -> Option<String> {
    let bytes = report.get(1..7)?;
    let is_set = bytes.iter().any(|&byte| byte != 0);
    let text = bytes.iter().rev().map(|byte| format!("{byte:02x}"));
    is_set.then(|| text.collect::<Vec<_>>().join("-"))
}

/// The same from the serial number that Windows has for Bluetooth devices.
fn address_of_serial(serial: &str) -> Option<String> {
    let is_address = serial.len() == 12 && serial.bytes().all(|c| c.is_ascii_hexdigit());
    is_address.then(|| {
        let parts = serial.as_bytes().chunks(2);
        let parts = parts.map(|part| String::from_utf8_lossy(part).to_lowercase());
        parts.collect::<Vec<_>>().join("-")
    })
}

/// `HIDAPI_DriverPS4_InitDevice` and `HIDAPI_DriverPS5_InitDevice`.
pub(super) fn start(info: &HidInfo, device: &dyn HidDevice) -> Option<Start> {
    let is_sony = info.vendor_id == VENDOR_SONY;
    let mut data = [0; FEATURE_LENGTH];
    let mut capabilities: &[u8] = &[];
    if !is_sony {
        // The answer has a length of 48 and says which console this is for.
        capabilities = read_feature(device, FEATURE_CAPABILITIES, &mut data);
        if capabilities.len() != 48 {
            capabilities = &[];
        }
    }
    let is_ps5 = match (known_kind(info), capabilities.get(2)) {
        (Some(kind), _) => kind == GamepadKind::Ps5,
        (None, Some(0x27)) => false,
        (None, Some(0x28)) => true,
        (None, _) => return None,
    };
    if capabilities.get(2) != Some(if is_ps5 { &0x28 } else { &0x27 }) {
        capabilities = &[];
    }

    let mut driver = PlayStation {
        is_ps5,
        is_sony,
        is_bluetooth: info.bus == Bus::Bluetooth,
        dongle: match ids(info) {
            (VENDOR_SONY, DS4_DONGLE) => Dongle::Marked,
            (VENDOR_NACON_ALT, NACON_REVOLUTION_5_PRO_PS4_WIRELESS)
            | (VENDOR_NACON_ALT, NACON_REVOLUTION_5_PRO_PS5_WIRELESS)
            | (VENDOR_RAZER, RAZER_WOLVERINE_V2_PRO_PS5_WIRELESS)
            | (VENDOR_RAZER, RAZER_RAIJU_V3_PRO_PS5_WIRELESS) => Dongle::Frozen,
            _ => Dongle::No,
        },
        is_connected: true,
        is_dualsense_edge: ids(info) == (VENDOR_SONY, DS5_EDGE),
        is_strikepad: ids(info) == (VENDOR_SONY, DS4_STRIKEPAD),
        has_sensors: is_sony,
        has_light: is_sony,
        has_rumble: is_sony,
        has_player_lights: is_sony && is_ps5,
        has_touchpad: is_sony,
        has_effects: false,
        guitar: Guitar::default(),
        has_other_layout: false,
        has_new_rumble: false,
        is_enhanced: false,
        gyroscope_units: 16.0,
        accelerometer_units: 8192.0,
        calibration: [Calibration {
            bias: 0.0,
            scale: 1.0,
        }; 6],
        last_tick: 0,
        ticks: 0,
        last_report: None,
        last_clock: None,
        good_checksums: 0,
        player: 0,
        rumble: [0; 2],
        light: None,
        light_state: LightState::Unknown,
        outbox: Vec::new(),
    };
    driver.read_capabilities(capabilities);
    driver.add_known_parts(info);

    let mut serial = address_of_serial(&info.serial);
    if is_ps5 {
        driver.start_ps5(device, &mut serial);
    } else {
        driver.start_ps4(device, &mut serial);
    }
    driver.is_connected = match driver.dongle {
        Dongle::No => true,
        Dongle::Marked => serial.is_some(),
        // SDL thinks so too, until there are reports.
        Dongle::Frozen => false,
    };
    let name = match (is_sony, is_ps5, driver.is_dualsense_edge) {
        (false, ..) => None,
        (_, false, _) => Some("PS4 Controller"),
        (_, true, false) => Some("DualSense Wireless Controller"),
        (_, true, true) => Some("DualSense Edge Wireless Controller"),
    };
    Some(Start {
        driver: Box::new(driver),
        name,
        serial,
        kind: Some(if is_ps5 {
            GamepadKind::Ps5
        } else {
            GamepadKind::Ps4
        }),
        ids: None,
        guid_type: 0,
        guid_version: None,
        mapping: None,
    })
}

impl PlayStation {
    fn read_capabilities(&mut self, data: &[u8]) {
        if data.is_empty() {
            return;
        }
        let has = |byte: usize, mask: u8| data[byte] & mask != 0;
        self.has_sensors = has(4, 0x02);
        self.has_light = has(4, 0x04);
        self.has_rumble = has(4, 0x08);
        self.has_touchpad = has(4, 0x40);
        self.has_player_lights = self.is_ps5 && has(20, 0x80);
        self.has_other_layout = self.is_ps5;
        const GUITAR: u8 = 1;
        if data[5] == GUITAR {
            self.guitar = Guitar {
                has_selector: has(24, 0x01),
                has_tilt: has(24, 0x02),
                has_whammy: has(24, 0x04),
            };
        }
        if !self.is_ps5 {
            let value = |at: usize| f32::from(u16::from_le_bytes([data[at], data[at + 1]]));
            if value(10) != 0.0 && value(12) != 0.0 {
                self.gyroscope_units = value(12) / value(10);
            }
            if value(14) != 0.0 && value(16) != 0.0 {
                self.accelerometer_units = value(16) / value(14);
            }
        }
    }

    /// Corrects what some controllers say, or don't.
    fn add_known_parts(&mut self, info: &HidInfo) {
        match ids(info) {
            (
                VENDOR_NACON_ALT,
                NACON_REVOLUTION_5_PRO_PS5_WIRED | NACON_REVOLUTION_5_PRO_PS5_WIRELESS,
            ) if self.has_other_layout => self.has_rumble = true,
            (
                VENDOR_RAZER,
                RAZER_WOLVERINE_V2_PRO_PS5_WIRED | RAZER_WOLVERINE_V2_PRO_PS5_WIRELESS,
            ) => {
                self.has_sensors = true;
                self.has_touchpad = true;
                self.has_other_layout = true;
            }
            (
                VENDOR_RAZER,
                RAZER_KITSUNE | RAZER_RAIJU_V3_PRO_PS5_WIRED | RAZER_RAIJU_V3_PRO_PS5_WIRELESS,
            ) => {
                self.has_touchpad = true;
                self.has_other_layout = true;
            }
            // The Raiju for the PS4 doesn't answer.
            (VENDOR_RAZER, _) if !self.is_ps5 => {
                self.has_rumble = true;
                self.has_touchpad = true;
            }
            _ => {}
        }
        self.has_effects = self.has_light || self.has_rumble || self.has_player_lights;
        // It says that it has a light, but hangs when that is set.
        if let (VENDOR_PDP, VICTRIX_FS_PRO | VICTRIX_FS_PRO_V2) = ids(info)
            && !self.is_ps5
        {
            self.has_effects = false;
        }
    }

    fn start_ps4(&mut self, device: &dyn HidDevice, serial: &mut Option<String>) {
        self.is_enhanced = true;
        if !self.is_sony || self.is_strikepad {
            return;
        }
        let mut data = [0; REPORT_LENGTH];
        if self.is_bluetooth {
            let size = device.read(&mut data, Duration::from_millis(16));
            self.is_enhanced =
                size.is_ok_and(|size| size > 0) && PS4_BLUETOOTH_STATES.contains(&data[0]);
        } else {
            let data = &mut data[..FEATURE_LENGTH];
            let found = address(read_feature(device, PS4_FEATURE_SERIAL, data));
            *serial = found.or(serial.take());
        }
    }

    fn start_ps5(&mut self, device: &dyn HidDevice, serial: &mut Option<String>) {
        let mut data = [0; REPORT_LENGTH];
        let size = device.read(&mut data, Duration::from_millis(16));
        self.is_enhanced = match size {
            Ok(64) => true,
            Ok(1..) => data[0] == PS5_BLUETOOTH_STATE,
            _ => false,
        };
        if !self.is_sony {
            return;
        }
        let mut firmware = 0;
        if self.is_enhanced {
            let found = address(read_feature(device, PS5_FEATURE_SERIAL, &mut data));
            *serial = found.or(serial.take());
            let data = &mut data[..FEATURE_LENGTH];
            let report = read_feature(device, PS5_FEATURE_FIRMWARE, data);
            if let Some(version) = report.get(44..46) {
                firmware = u16::from_le_bytes([version[0], version[1]]);
            }
        }
        // It is most likely new if it doesn't tell.
        self.has_new_rumble = self.is_dualsense_edge || firmware == 0 || firmware >= 0x0224;
    }

    /// Reads what the values of a sensor at rest and at some speeds are.
    fn read_calibration(&self, device: &dyn HidDevice) -> Option<[Calibration; 6]> {
        const LENGTH: usize = 35;
        if !self.is_ps5 && !self.is_sony {
            return None;
        }
        let mut data = [0; FEATURE_LENGTH];
        for _ in 0..5 {
            let mut report = if self.is_ps5 {
                read_feature(device, PS5_FEATURE_CALIBRATION, &mut data)
            } else {
                read_feature(device, PS4_FEATURE_CALIBRATION, &mut data)
            };
            if report.len() < LENGTH {
                return None;
            }
            if !self.is_ps5 && self.is_bluetooth {
                report = read_feature(device, PS4_FEATURE_CALIBRATION_BLUETOOTH, &mut data);
                if report.len() < LENGTH {
                    return None;
                }
            }
            // All zeros can come right after the connection.
            if report[1..].iter().any(|&byte| byte != 0) {
                return self.calibration_of(report);
            }
            thread::sleep(Duration::from_millis(2));
        }
        None
    }

    fn calibration_of(&self, data: &[u8]) -> Option<[Calibration; 6]> {
        const MAX_BIAS: f32 = 1024.0;
        const MAX_ERROR: f32 = 0.5;
        // The values are numbered from 0, behind the report's id.
        let value = |index: usize| {
            f32::from(i16::from_le_bytes([
                data[1 + index * 2],
                data[2 + index * 2],
            ]))
        };
        let has_pairs = self.is_ps5 || !(self.is_bluetooth || self.dongle == Dongle::Marked);
        let speed = (value(9) + value(10)) * self.gyroscope_units;
        let gyroscope = |axis: usize| {
            let bias = value(axis);
            let (plus, minus) = if has_pairs {
                (value(3 + axis * 2), value(4 + axis * 2))
            } else {
                (value(3 + axis), value(6 + axis))
            };
            let range = (plus - bias).abs() + (minus - bias).abs();
            Calibration {
                bias,
                scale: speed / range,
            }
        };
        let accelerometer = |axis: usize| {
            let (plus, minus) = (value(11 + axis * 2), value(12 + axis * 2));
            let range = plus - minus;
            Calibration {
                bias: plus - (range / 2.0).trunc(),
                scale: 2.0 * self.accelerometer_units / range,
            }
        };
        let calibration = std::array::from_fn(|index| match index {
            0..3 => gyroscope(index),
            _ => accelerometer(index - 3),
        });
        // Some controllers have nonsense there. This is false for NaN too.
        let is_good =
            |one: &Calibration| one.bias.abs() <= MAX_BIAS && (1.0 - one.scale).abs() <= MAX_ERROR;
        calibration.iter().all(is_good).then_some(calibration)
    }

    /// Whether the report is about a controller, and not broken.
    fn is_valid(&mut self, data: &[u8]) -> bool {
        if self.dongle == Dongle::Frozen && data[0] == REPORT_STATE {
            let clock = if self.is_ps5 {
                data.get(12..16)
                    .map(|clock| [clock[0], clock[1], clock[2], clock[3]])
            } else {
                data.get(10..12).map(|clock| [clock[0], clock[1], 0, 0])
            };
            if clock.is_some() {
                let last = std::mem::replace(&mut self.last_clock, clock);
                if last.is_none() || last == clock {
                    return false;
                }
            }
        }
        if self.is_ps5 {
            return match data[0] {
                REPORT_STATE => true,
                PS5_BLUETOOTH_STATE => has_checksum(data),
                _ => false,
            };
        }
        match data[0] {
            // Ten bytes are a short report.
            REPORT_STATE => data.len() == 10 || (data.len() >= 64 && data[31] & 0x04 == 0),
            id if PS4_BLUETOOTH_STATES.contains(&id) => {
                if data.len() < 78 || data[1] & 0x80 == 0 {
                    return false;
                }
                // Some controllers have no checksums. One that has can't have
                // a wrong one.
                if has_checksum(&data[..78]) {
                    self.good_checksums = self.good_checksums.saturating_add(1);
                    true
                } else {
                    self.good_checksums = self.good_checksums.saturating_sub(1);
                    self.good_checksums < 3
                }
            }
            _ => false,
        }
    }

    fn handle_report(&mut self, joystick: &mut Joystick, data: &[u8]) {
        if !self.is_ps5 {
            if data[0] == REPORT_STATE {
                self.handle_ps4(joystick, &data[1..]);
            } else {
                self.is_enhanced = true;
                self.handle_ps4(joystick, &data[3..]);
            }
        } else if data[0] == REPORT_STATE {
            if matches!(data.len(), 10 | 78) {
                handle_short(joystick, &data[1..]);
            } else {
                self.handle_ps5(joystick, &data[1..]);
            }
        } else {
            self.is_enhanced = true;
            self.handle_ps5(joystick, &data[2..]);
        }
    }

    fn handle_ps4(&mut self, joystick: &mut Joystick, data: &[u8]) {
        const LENGTH: usize = 54;
        handle_short(joystick, data);
        if data.len() < LENGTH || !self.is_enhanced {
            return;
        }
        if self.is_sony {
            let level = data[29] & 0x0f;
            let percent = (level * 10 + 5).min(100);
            let battery = match (data[29] & 0x10 != 0, level) {
                (false, _) => Some((PowerState::Discharging, percent)),
                (true, 0..=10) => Some((PowerState::Charging, percent)),
                (true, 11) => Some((PowerState::Charged, 100)),
                _ => None,
            };
            if let Some((state, percent)) = battery {
                joystick.send_battery(Battery { state, percent });
            }
        }
        self.handle_touchpad(joystick, &data[34..], 920.0);
        if self.has_sensors && joystick.has_enabled_sensor() {
            // One tick is 16/3 microseconds.
            let time = self.count_short_ticks(&data[9..]) * 16_000 / 3;
            self.send_sensors(joystick, &data[12..], Duration::from_nanos(time));
        }
        self.handle_guitar(joystick, &data[42..], &data[9..]);
    }

    fn handle_ps5(&mut self, joystick: &mut Joystick, data: &[u8]) {
        let length = if self.has_other_layout { 48 } else { 54 };
        if data.len() < length {
            return;
        }
        send_parts(joystick, data, &data[7..10], [data[4], data[5]]);
        for (mask, button) in PS5_BUTTONS {
            joystick.send_button(button, data[9] & mask != 0);
        }

        let touchpad = if self.has_other_layout { 31 } else { 32 };
        self.handle_touchpad(joystick, &data[touchpad..], 1070.0);

        let byte = data[if self.has_other_layout { 29 } else { 52 }];
        let (status, level) = (byte >> 4, byte & 0x0f);
        let percent = (level * 10 + 5).min(100);
        let battery = match status {
            // It doesn't know.
            _ if self.has_other_layout && level == 0x0c => None,
            0 => Some((PowerState::Discharging, percent)),
            1 => Some((PowerState::Charging, percent)),
            2 => Some((PowerState::Charged, 100)),
            _ => None,
        };
        if let Some((state, percent)) = battery {
            joystick.send_battery(Battery { state, percent });
        }

        let tick = u32::from_le_bytes([data[27], data[28], data[29], data[30]]);
        if self.has_sensors && joystick.has_enabled_sensor() {
            let time = if self.has_other_layout {
                self.count_short_ticks(&data[27..]) * 1000
            } else {
                self.ticks += u64::from(tick.wrapping_sub(self.last_tick));
                self.last_tick = tick;
                self.ticks * 1000 / 3
            };
            self.send_sensors(joystick, &data[15..], Duration::from_nanos(time));
        }
        if self.has_other_layout {
            self.handle_guitar(joystick, &data[40..], &data[27..]);
        }

        if self.light_state == LightState::Waiting {
            let can_tell = self.has_sensors && !self.has_other_layout;
            if !can_tell || tick >= PS5_ANIMATION_END {
                self.send_effects(PS5_LIGHT_RESET);
                self.light_state = LightState::Ready;
                self.send_effects(PS5_LIGHT | PS5_PLAYER_LIGHTS);
            }
        }
    }

    /// Four bytes for each finger: a counter, whose upper bit is there when
    /// nothing touches, and the position with 12 bits for each axis.
    fn handle_touchpad(&self, joystick: &mut Joystick, data: &[u8], height: f32) {
        const WIDTH: f32 = 1920.0;
        if !self.has_touchpad {
            return;
        }
        for (finger, data) in data.chunks(4).take(2).enumerate() {
            let is_down = data[0] & 0x80 == 0;
            let x = u16::from_le_bytes([data[1], data[2] & 0x0f]);
            let y = u16::from(data[2] >> 4) | u16::from(data[3]) << 4;
            let touch = [f32::from(x) / WIDTH, f32::from(y) / height, 1.0];
            joystick.send_touch(0, finger, is_down.then_some(touch));
        }
    }

    /// Counts the ticks of a clock with 16 bits.
    fn count_short_ticks(&mut self, data: &[u8]) -> u64 {
        let tick = u16::from_le_bytes([data[0], data[1]]);
        self.ticks += u64::from(tick.wrapping_sub(self.last_tick as u16));
        self.last_tick = tick.into();
        self.ticks
    }

    /// The gyroscope comes first, then the accelerometer.
    fn send_sensors(&self, joystick: &mut Joystick, data: &[u8], time: Duration) {
        let value = |index: usize| {
            let Calibration { bias, scale } = self.calibration[index];
            let raw = i16::from_le_bytes([data[index * 2], data[index * 2 + 1]]);
            (f32::from(raw) - bias) * scale
        };
        let mut gyroscope_scale = 1f32.to_radians() / self.gyroscope_units;
        let mut accelerometer_scale = GRAVITY / self.accelerometer_units;
        if self.is_strikepad {
            // It gives half of everything, and accelerates to the wrong side.
            gyroscope_scale *= 2.0;
            accelerometer_scale *= -2.0;
        }
        let gyroscope = [0, 1, 2].map(|index| value(index) * gyroscope_scale);
        let acceleration = [3, 4, 5].map(|index| value(index) * accelerometer_scale);
        joystick.send_sensor(Sensor::Gyroscope, time, gyroscope);
        joystick.send_sensor(Sensor::Accelerometer, time, acceleration);
    }

    fn handle_guitar(&mut self, joystick: &mut Joystick, data: &[u8], clock: &[u8]) {
        /// The positions are the same as with instruments for the PS3.
        const SELECTOR: [i16; 5] = [24576, 11008, -1792, -13568, -26880];
        if self.guitar.has_whammy {
            joystick.send_axis(Axis::RightX as usize, axis(data[1]));
        }
        if self.guitar.has_selector
            && let Some(&position) = SELECTOR.get(usize::from(data[0]))
        {
            joystick.send_axis(Axis::RightY as usize, position);
        }
        if self.guitar.has_tilt {
            if joystick.has_enabled_sensor() && !self.has_sensors {
                let ticks = self.count_short_ticks(clock);
                let tilt = f32::from(data[2]) / 255.0 * GRAVITY;
                let time = Duration::from_micros(ticks);
                joystick.send_sensor(Sensor::Accelerometer, time, [tilt, 0.0, 0.0]);
            }
            joystick.send_button(Button::RightShoulder as usize, data[2] > 0xf0);
        }
    }

    fn show_player(&mut self) {
        self.send_effects(if self.is_ps5 {
            PS5_LIGHT | PS5_PLAYER_LIGHTS
        } else {
            PS4_LIGHT
        });
    }

    /// Queues a report with the present state of these effects.
    fn send_effects(&mut self, mask: u8) {
        if let Some(report) = self.effects(mask) {
            self.outbox.push(report);
        }
    }

    fn effects(&mut self, mask: u8) -> Option<Vec<u8>> {
        if !self.has_effects {
            return None;
        }
        let report = if self.is_ps5 {
            let is_light = mask & (PS5_LIGHT | PS5_PLAYER_LIGHTS) != 0;
            if self.is_bluetooth
                && self.is_enhanced
                && is_light
                && self.light_state != LightState::Ready
            {
                self.light_state = LightState::Waiting;
                return None;
            }
            self.ps5_effects(mask)
        } else {
            self.ps4_effects(mask)
        };
        Some(self.finish(report))
    }

    /// Adds what Bluetooth needs.
    fn finish(&self, mut report: Vec<u8>) -> Vec<u8> {
        if self.is_bluetooth {
            let end = report.len() - 4;
            let checksum = crc32(0xa2, &report[..end]);
            report[end..].copy_from_slice(&checksum.to_le_bytes());
        }
        report
    }

    /// An empty report, and where the effects start.
    fn ps4_frame(&self, mask: u8) -> (Vec<u8>, usize) {
        if self.is_bluetooth && self.is_sony {
            let mut report = vec![0; 78];
            report[0] = PS4_BLUETOOTH_EFFECTS;
            // This has HID data and a checksum.
            report[1] = 0xc0 | PS4_REPORT_INTERVAL;
            report[3] = mask;
            (report, 6)
        } else {
            let mut report = vec![0; 32];
            report[0] = PS4_EFFECTS;
            // Some others want everything at once.
            report[1] = if self.is_sony {
                mask
            } else {
                PS4_RUMBLE | PS4_LIGHT | PS4_BLINK
            };
            (report, 4)
        }
    }

    /// `HIDAPI_DriverPS4_UpdateEffects`.
    fn ps4_effects(&self, mask: u8) -> Vec<u8> {
        let (mut report, offset) = self.ps4_frame(mask);
        if self.has_rumble {
            let [low, high] = self.rumble;
            report[offset] = high;
            report[offset + 1] = low;
        }
        if self.has_light {
            let color = self
                .light
                .unwrap_or(PS4_COLORS[self.player % PS4_COLORS.len()]);
            report[offset + 2..offset + 5].copy_from_slice(&color);
        }
        report
    }

    /// `HIDAPI_DriverPS5_UpdateEffects`.
    fn ps5_effects(&self, mask: u8) -> Vec<u8> {
        let (mut report, offset) = self.ps5_frame();
        self.fill_ps5_effects(&mut report[offset..], mask);
        report
    }

    /// An empty report, and where the effects start.
    fn ps5_frame(&self) -> (Vec<u8>, usize) {
        if self.is_bluetooth {
            let mut report = vec![0; 78];
            report[0] = PS5_BLUETOOTH_EFFECTS;
            report[2] = 0x10;
            (report, 3)
        } else {
            let mut report = vec![0; 48];
            report[0] = PS5_EFFECTS;
            (report, 1)
        }
    }

    fn fill_ps5_effects(&self, effects: &mut [u8], mask: u8) {
        if self.has_rumble {
            // Without the bits, the controller plays sounds with its motors.
            const NO_SOUND: u8 = 0x02;
            if self.rumble != [0, 0] {
                effects[0] |= NO_SOUND;
                let [low, high] = self.rumble;
                if self.has_new_rumble {
                    effects[38] |= 0x04;
                    (effects[2], effects[3]) = (high, low);
                } else {
                    effects[0] |= 0x01;
                    // Otherwise this is stronger than other controllers.
                    (effects[2], effects[3]) = (high >> 1, low >> 1);
                }
            }
            if mask & PS5_RUMBLE_START != 0 {
                effects[0] |= NO_SOUND;
            }
        }
        if self.has_light {
            if mask & PS5_LIGHT_RESET != 0 {
                effects[1] |= 0x08;
            }
            if mask & PS5_LIGHT != 0 {
                effects[1] |= 0x04;
                let color = self
                    .light
                    .unwrap_or(PS5_COLORS[self.player % PS5_COLORS.len()]);
                effects[44..47].copy_from_slice(&color);
            }
        }
        if self.has_player_lights && mask & PS5_PLAYER_LIGHTS != 0 {
            /// Changes the lights at once instead of fading.
            const AT_ONCE: u8 = 0x20;
            effects[1] |= 0x10;
            effects[43] = PLAYER_LIGHTS[self.player % PLAYER_LIGHTS.len()] | AT_ONCE;
        }
    }

    /// A report without a checksum, which does nothing. It makes Windows
    /// notice when a Bluetooth controller is gone.
    fn send_nothing(&mut self) {
        let mut report = vec![0; 78];
        if self.is_ps5 {
            report[..2].copy_from_slice(&[PS5_BLUETOOTH_EFFECTS, 0x02]);
        } else {
            report[..2].copy_from_slice(&[PS4_BLUETOOTH_EFFECTS, 0xc0]);
        }
        self.outbox.push(report);
    }

    fn handle_silence(&mut self, now: Duration) {
        let last_report = *self.last_report.get_or_insert(now);
        if now < last_report + SILENCE {
            return;
        }
        if self.dongle != Dongle::No {
            self.is_connected = false;
        } else if self.is_bluetooth {
            if self.is_enhanced {
                self.send_nothing();
                self.last_report = Some(now);
            } else if self.is_ps5 {
                self.is_connected = false;
            }
        }
    }
}

fn axis(value: u8) -> i16 {
    (i32::from(value) * 257 - 32768) as i16
}

/// The parts that all reports have. The sticks are at the start of `sticks`.
fn send_parts(joystick: &mut Joystick, sticks: &[u8], buttons: &[u8], triggers: [u8; 2]) {
    const FIRST: [(u8, Button); 4] = [
        (0x10, Button::West),
        (0x20, Button::South),
        (0x40, Button::East),
        (0x80, Button::North),
    ];
    const SECOND: [(u8, Button); 6] = [
        (0x01, Button::LeftShoulder),
        (0x02, Button::RightShoulder),
        (0x10, Button::Back),
        (0x20, Button::Start),
        (0x40, Button::LeftStick),
        (0x80, Button::RightStick),
    ];
    for (mask, button) in FIRST {
        joystick.send_button(button as usize, buttons[0] & mask != 0);
    }
    joystick.send_hat(0, hat_from_clock(buttons[0] & 0x0f));
    for (mask, button) in SECOND {
        joystick.send_button(button as usize, buttons[1] & mask != 0);
    }
    let axes = [Axis::LeftTrigger, Axis::RightTrigger];
    for ((axis_name, value), mask) in axes.into_iter().zip(triggers).zip([0x04, 0x08]) {
        // Some arcade sticks have only the bits.
        let is_pressed = value == 0 && buttons[1] & mask != 0;
        let value = if is_pressed { 0xff } else { value };
        joystick.send_axis(axis_name as usize, axis(value));
    }
    let axes = [Axis::LeftX, Axis::LeftY, Axis::RightX, Axis::RightY];
    for (axis_name, &value) in axes.into_iter().zip(sticks) {
        joystick.send_axis(axis_name as usize, axis(value));
    }
}

/// A short report, or the start of a PS4 controller's long one.
fn handle_short(joystick: &mut Joystick, data: &[u8]) {
    if data.len() < 9 {
        return;
    }
    send_parts(joystick, data, &data[4..7], [data[7], data[8]]);
    // The other bits are a counter.
    joystick.send_button(Button::Guide as usize, data[6] & 0x01 != 0);
    joystick.send_button(TOUCHPAD, data[6] & 0x02 != 0);
}

/// The usual checksum of a report and the byte that Bluetooth has before it.
fn crc32(header: u8, data: &[u8]) -> u32 {
    let bytes = std::iter::once(&header).chain(data);
    !bytes.fold(!0, |crc, &byte| {
        (0..8).fold(crc ^ u32::from(byte), |crc, _| {
            (crc >> 1) ^ (0xedb8_8320 & (crc & 1).wrapping_neg())
        })
    })
}

/// Whether the last four bytes are the right checksum for the others.
fn has_checksum(data: &[u8]) -> bool {
    data.split_last_chunk()
        .is_some_and(|(data, checksum)| crc32(0xa1, data) == u32::from_le_bytes(*checksum))
}

impl Driver for PlayStation {
    fn joystick(&self) -> Joystick {
        let mut joystick = Joystick::new_gamepad(match (self.is_ps5, self.has_touchpad) {
            _ if self.is_dualsense_edge => 17,
            (true, true) => 13,
            (false, true) => 12,
            (_, false) => 11,
        });
        let rate = if self.is_ps5 && (self.is_bluetooth || self.is_dualsense_edge) {
            1000.0
        } else {
            250.0
        };
        if self.has_sensors {
            joystick.add_sensor(Sensor::Gyroscope, rate);
        }
        if self.has_sensors || self.guitar.has_tilt {
            joystick.add_sensor(Sensor::Accelerometer, rate);
        }
        if self.has_touchpad {
            joystick.add_touchpad(2);
        }
        joystick
    }

    fn is_connected(&self) -> bool {
        self.is_connected
    }

    fn open(&mut self, _: &dyn HidDevice, player: usize) {
        self.player = player;
        self.rumble = [0; 2];
        self.light = None;
        self.last_report = None;
        self.light_state = LightState::Unknown;
        self.outbox.clear();
        // The first one is what turns on the long reports.
        self.send_effects(0);
        self.show_player();
    }

    fn set_player(&mut self, _: &dyn HidDevice, player: usize) {
        self.player = player;
        self.show_player();
    }

    fn update(
        &mut self,
        device: &dyn HidDevice,
        joystick: &mut Joystick,
        now: Duration,
    ) -> io::Result<()> {
        let mut data = [0; REPORT_LENGTH];
        let mut has_report = false;
        loop {
            let size = device.read(&mut data, Duration::ZERO)?;
            if size == 0 {
                break;
            }
            let data = &data[..size];
            if !self.is_valid(data) {
                continue;
            }
            has_report = true;
            self.last_report = Some(now);
            if !self.is_connected {
                self.is_connected = true;
                return Ok(());
            }
            self.handle_report(joystick, data);
        }
        if !has_report && self.is_connected {
            self.handle_silence(now);
        }
        Ok(())
    }

    fn set_sensors_enabled(&mut self, device: &dyn HidDevice, is_enabled: bool) -> io::Result<()> {
        if is_enabled && self.has_sensors {
            let calibration = self.read_calibration(device);
            self.calibration = calibration.unwrap_or(
                [Calibration {
                    bias: 0.0,
                    scale: 1.0,
                }; 6],
            );
        }
        Ok(())
    }

    fn can_set_light(&self) -> bool {
        self.has_light && self.has_effects
    }

    fn set_light(&mut self, _: &dyn HidDevice, color: [u8; 3]) -> io::Result<()> {
        self.light = Some(color);
        self.send_effects(if self.is_ps5 { PS5_LIGHT } else { PS4_LIGHT });
        Ok(())
    }

    /// The data is `DS4EffectsState_t` or `DS5EffectsState_t`.
    fn send_effect(&mut self, _: &dyn HidDevice, data: &[u8]) -> io::Result<()> {
        if !self.has_effects {
            return Err(io::ErrorKind::Unsupported.into());
        }
        let (mut report, offset) = if self.is_ps5 {
            self.ps5_frame()
        } else {
            self.ps4_frame(PS4_RUMBLE | PS4_LIGHT)
        };
        for (to, from) in report[offset..].iter_mut().zip(data) {
            *to = *from;
        }
        self.outbox.push(self.finish(report));
        Ok(())
    }

    fn can_rumble(&self) -> bool {
        self.has_rumble && self.has_effects
    }

    fn rumble(&mut self, low: u16, high: u16) -> Option<Vec<u8>> {
        if !self.can_rumble() {
            return None;
        }
        if self.is_ps5 && self.rumble == [0, 0] {
            self.send_effects(PS5_RUMBLE_START);
        }
        self.rumble = [low, high].map(|value| (value >> 8) as u8);
        self.effects(if self.is_ps5 { 0 } else { PS4_RUMBLE })
    }

    fn take_reports(&mut self) -> Vec<Vec<u8>> {
        std::mem::take(&mut self.outbox)
    }

    fn report_header_length(&self) -> usize {
        // Up to the bits for what a report changes.
        match (self.is_ps5, self.is_bluetooth) {
            (true, true) => 5,
            (true, false) => 3,
            (false, _) => 4,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::hid::fake::FakeDevice;
    use crate::joystick::{Change, hat};

    fn info(product_id: u16, bus: Bus) -> HidInfo {
        HidInfo {
            vendor_id: VENDOR_SONY,
            product_id,
            bus,
            serial: "A1B2C3D4E5F6".to_owned(),
            ..Default::default()
        }
    }

    fn with_checksum(mut report: Vec<u8>, header: u8) -> Vec<u8> {
        let end = report.len() - 4;
        let checksum = crc32(header, &report[..end]);
        report[end..].copy_from_slice(&checksum.to_le_bytes());
        report
    }

    /// The report of a DualShock 4 at rest, changed at some bytes.
    fn ps4(changes: &[(usize, &[u8])]) -> Vec<u8> {
        let mut report = vec![0; 64];
        report[..6].copy_from_slice(&[1, 128, 128, 128, 128, 8]);
        change(&mut report, changes);
        report
    }

    fn ps5(changes: &[(usize, &[u8])]) -> Vec<u8> {
        let mut report = vec![0; 64];
        report[..5].copy_from_slice(&[1, 128, 128, 128, 128]);
        report[8] = 8;
        change(&mut report, changes);
        report
    }

    fn change(report: &mut [u8], changes: &[(usize, &[u8])]) {
        for (at, bytes) in changes {
            report[*at..at + bytes.len()].copy_from_slice(bytes);
        }
    }

    /// Lets a driver read these reports.
    fn read(info: &HidInfo, reports: &[Vec<u8>]) -> (Joystick, Vec<Change>) {
        let device = FakeDevice::default();
        let mut driver = start(info, &device).unwrap().driver;
        let mut joystick = driver.joystick();
        joystick.enable_sensor(Sensor::Gyroscope, true);
        joystick.enable_sensor(Sensor::Accelerometer, true);
        for report in reports {
            device.push(report);
        }
        driver
            .update(&device, &mut joystick, Duration::ZERO)
            .unwrap();
        let changes = joystick.take_changes();
        (joystick, changes)
    }

    fn pressed(joystick: &Joystick) -> Vec<usize> {
        let buttons = joystick.buttons().iter().enumerate();
        buttons
            .filter_map(|(number, &is_down)| is_down.then_some(number))
            .collect()
    }

    #[test]
    fn checksum_is_the_usual_one() {
        assert_eq!(crc32(b'1', b"23456789"), 0xcbf4_3926);
    }

    #[test]
    fn every_button() {
        let common = [
            (0, 0x10, Button::West as usize),
            (0, 0x20, Button::South as usize),
            (0, 0x40, Button::East as usize),
            (0, 0x80, Button::North as usize),
            (1, 0x01, Button::LeftShoulder as usize),
            (1, 0x02, Button::RightShoulder as usize),
            (1, 0x10, Button::Back as usize),
            (1, 0x20, Button::Start as usize),
            (1, 0x40, Button::LeftStick as usize),
            (1, 0x80, Button::RightStick as usize),
            (2, 0x01, Button::Guide as usize),
            (2, 0x02, TOUCHPAD),
        ];
        for (byte, mask, button) in common {
            let mask = [if byte == 0 { mask | 8 } else { mask }];
            let (joystick, _) = read(&info(DS4, Bus::Usb), &[ps4(&[(5 + byte, &mask)])]);
            assert_eq!(pressed(&joystick), [button]);
            let (joystick, _) = read(&info(DS5, Bus::Usb), &[ps5(&[(8 + byte, &mask)])]);
            assert_eq!(pressed(&joystick), [button]);
        }
        let all = ps5(&[(10, &[0xff])]);
        let (joystick, _) = read(&info(DS5, Bus::Usb), std::slice::from_ref(&all));
        assert_eq!(pressed(&joystick), [5, 11, 12]);
        let (joystick, _) = read(&info(DS5_EDGE, Bus::Usb), &[all]);
        assert_eq!(pressed(&joystick), [5, 11, 12, 13, 14, 15, 16]);
        // The counter is not a button.
        let (joystick, _) = read(&info(DS4, Bus::Usb), &[ps4(&[(7, &[0xfc])])]);
        assert_eq!(pressed(&joystick), []);
    }

    #[test]
    fn axes_hat_and_battery() {
        let axes = [255, 0, 0, 255, 32768, 0].map(|value: u32| value as u8);
        let report = ps4(&[(1, &axes[..4]), (5, &[1, 0x04]), (8, &[0, 128]), (30, &[7])]);
        let (joystick, _) = read(&info(DS4, Bus::Usb), &[report]);
        let expected = [32767, -32768, -32768, 32767, 32767, 128];
        assert_eq!(joystick.axes().collect::<Vec<_>>(), expected);
        assert_eq!(joystick.hats(), [hat::UP | hat::RIGHT]);
        let battery = |state, percent| Some(Battery { state, percent });
        assert_eq!(joystick.battery(), battery(PowerState::Discharging, 75));

        let report = ps5(&[
            (1, &axes[..4]),
            (5, &[0, 128]),
            (8, &[1, 0x04]),
            (53, &[0x13]),
        ]);
        let (joystick, _) = read(&info(DS5, Bus::Usb), &[report]);
        assert_eq!(joystick.axes().collect::<Vec<_>>(), expected);
        assert_eq!(joystick.hats(), [hat::UP | hat::RIGHT]);
        assert_eq!(joystick.battery(), battery(PowerState::Charging, 35));
    }

    #[test]
    fn bluetooth_reports_need_a_checksum() {
        let mut report = vec![0; 78];
        report[..2].copy_from_slice(&[0x11, 0xc0]);
        report[3..].copy_from_slice(&[&ps4(&[(5, &[0x28])])[1..], &[0; 12][..]].concat());
        let good = with_checksum(report, 0xa1);
        let bluetooth = info(DS4, Bus::Bluetooth);
        assert_eq!(
            pressed(&read(&bluetooth, std::slice::from_ref(&good)).0),
            [0]
        );
        let mut bad = good.clone();
        bad[7] = 0x48;
        // Until some were right, it can be a controller that has none.
        assert_eq!(
            pressed(&read(&bluetooth, std::slice::from_ref(&bad)).0),
            [1]
        );
        let reports = [good.clone(), good.clone(), good.clone(), good, bad];
        assert_eq!(pressed(&read(&bluetooth, &reports).0), [0]);

        let mut report = vec![0; 78];
        report[0] = 0x31;
        report[2..65].copy_from_slice(&ps5(&[(8, &[0x28])])[1..]);
        let good = with_checksum(report.clone(), 0xa1);
        let bluetooth = info(DS5, Bus::Bluetooth);
        assert_eq!(pressed(&read(&bluetooth, &[good]).0), [0]);
        assert_eq!(pressed(&read(&bluetooth, &[report]).0), []);
        // The short reports, which Windows makes longer.
        let mut report = vec![0; 78];
        report[..6].copy_from_slice(&[1, 128, 128, 128, 128, 0x28]);
        assert_eq!(pressed(&read(&bluetooth, &[report]).0), [0]);
    }

    fn calibration(id: u8, has_pairs: bool) -> Vec<u8> {
        let speeds: [i16; 6] = if has_pairs {
            [8650, -8630, 8640, -8640, 8640, -8640]
        } else {
            [8650, 8640, 8640, -8630, -8640, -8640]
        };
        let rest = [540, 540, 8192, -8192, 8292, -8092, 8192, -8192];
        let values = [10, 0, 0].into_iter().chain(speeds).chain(rest);
        let mut report = vec![id];
        report.extend(values.flat_map(i16::to_le_bytes));
        report.resize(41, 0);
        report
    }

    #[test]
    fn sensors_are_calibrated() {
        let sensors: Vec<u8> = [10 + 160i16, -160, 0, 0, 8292, 0]
            .into_iter()
            .flat_map(i16::to_le_bytes)
            .collect();
        let expected = [
            (
                Sensor::Gyroscope,
                [10f32.to_radians(), -10f32.to_radians(), 0.0],
            ),
            (Sensor::Accelerometer, [0.0, GRAVITY, 0.0]),
        ];
        for (product_id, has_pairs, report) in [
            (DS4, true, ps4(&[(10, &[3, 0]), (13, &sensors)])),
            (DS4_DONGLE, false, ps4(&[(10, &[3, 0]), (13, &sensors)])),
            (DS5, true, ps5(&[(28, &[48, 0]), (16, &sensors)])),
        ] {
            let device = FakeDevice::default();
            device.set_feature(&calibration(2, has_pairs));
            let mut driver = start(&info(product_id, Bus::Usb), &device).unwrap().driver;
            let mut joystick = driver.joystick();
            joystick.enable_sensor(Sensor::Gyroscope, true);
            joystick.enable_sensor(Sensor::Accelerometer, true);
            driver.set_sensors_enabled(&device, true).unwrap();
            device.push(&report);
            driver
                .update(&device, &mut joystick, Duration::ZERO)
                .unwrap();
            let mut found = 0;
            for change in joystick.take_changes() {
                if let Change::Sensor {
                    sensor,
                    data,
                    sensor_time,
                } = change
                {
                    let (name, values) = expected[found];
                    assert_eq!(sensor, name);
                    let is_close = data.iter().zip(values).all(|(a, b)| (a - b).abs() < 1e-3);
                    assert!(is_close, "{product_id:#x}: {data:?} is not {values:?}");
                    assert_eq!(sensor_time, Duration::from_micros(16));
                    found += 1;
                }
            }
            assert_eq!(found, 2);
        }
    }

    #[test]
    fn rumble_and_light_of_a_ps4_controller() {
        let device = FakeDevice::default();
        let mut driver = start(&info(DS4, Bus::Usb), &device).unwrap().driver;
        driver.open(&device, 1);
        let reports = driver.take_reports();
        assert_eq!(reports.len(), 2);
        assert_eq!(reports[1][..9], [5, 2, 0, 0, 0, 0, 0x40, 0, 0]);
        let report = driver.rumble(0xffff, 0x8000).unwrap();
        assert_eq!(report[..9], [5, 1, 0, 0, 0x80, 0xff, 0x40, 0, 0]);
        assert_eq!(report.len(), 32);

        let mut driver = start(&info(DS4, Bus::Bluetooth), &device).unwrap().driver;
        let report = driver.rumble(0xffff, 0x8000).unwrap();
        assert_eq!(
            report[..11],
            [0x11, 0xc4, 0, 1, 0, 0, 0x80, 0xff, 0, 0, 0x40]
        );
        assert_eq!(report, with_checksum(report.clone(), 0xa2));
    }

    #[test]
    fn rumble_and_light_of_a_ps5_controller() {
        let device = FakeDevice::default();
        let mut driver = start(&info(DS5, Bus::Usb), &device).unwrap().driver;
        driver.open(&device, 0);
        let reports = driver.take_reports();
        assert_eq!(reports.len(), 2);
        assert_eq!(reports[1][..3], [2, 0, 0x14]);
        assert_eq!(reports[1][44..48], [0x24, 0, 0, 0x40]);
        let report = driver.rumble(0xffff, 0x8000).unwrap();
        assert_eq!(report[..5], [2, 2, 0, 0x80, 0xff]);
        assert_eq!((report[39], report.len()), (4, 48));
        assert_eq!(driver.take_reports()[0][..5], [2, 2, 0, 0, 0]);
        driver.rumble(1, 1).unwrap();
        assert!(driver.take_reports().is_empty());
        let report = driver.rumble(0, 0).unwrap();
        assert_eq!(report[..5], [2, 0, 0, 0, 0]);
    }

    #[test]
    fn light_waits_for_the_animation() {
        let state = |tick: u32| {
            let mut report = vec![0; 78];
            report[0] = 0x31;
            report[2..65].copy_from_slice(&ps5(&[(28, &tick.to_le_bytes())])[1..]);
            with_checksum(report, 0xa1)
        };
        let device = FakeDevice::default();
        device.push(&state(1000));
        let mut driver = start(&info(DS5, Bus::Bluetooth), &device).unwrap().driver;
        driver.open(&device, 0);
        assert_eq!(driver.take_reports().len(), 1);
        let mut joystick = driver.joystick();
        for (tick, count) in [
            (2000, 0),
            (PS5_ANIMATION_END, 2),
            (PS5_ANIMATION_END + 1, 0),
        ] {
            device.push(&state(tick));
            driver
                .update(&device, &mut joystick, Duration::ZERO)
                .unwrap();
            assert_eq!(driver.take_reports().len(), count);
        }
    }

    #[test]
    fn others_are_asked_what_they_are() {
        let hori = HidInfo {
            vendor_id: 0x0f0d,
            product_id: 0xfffe,
            ..Default::default()
        };
        assert!(is_supported(&hori));
        let device = FakeDevice::default();
        assert!(start(&hori, &device).is_none());

        let mut capabilities = vec![0; 48];
        capabilities[0] = 3;
        capabilities[2] = 0x28;
        capabilities[4] = 0x08;
        capabilities[5] = 1;
        capabilities[24] = 0x07;
        device.set_feature(&capabilities);
        let found = start(&hori, &device).unwrap();
        assert_eq!(found.kind, Some(GamepadKind::Ps5));
        assert_eq!(found.name, None);
        let mut driver = found.driver;
        assert!(driver.can_rumble());
        let mut joystick = driver.joystick();
        assert_eq!(joystick.buttons().len(), 11);
        assert!(joystick.sensor_rate(Sensor::Gyroscope).is_none());
        assert!(joystick.enable_sensor(Sensor::Accelerometer, true));
        // A guitar's selector, whammy bar and tilt.
        device.push(&ps5(&[(41, &[1, 255, 255])]));
        driver
            .update(&device, &mut joystick, Duration::ZERO)
            .unwrap();
        let axes: Vec<_> = joystick.axes().collect();
        assert_eq!(axes[2..4], [32767, 11008]);
        assert_eq!(pressed(&joystick), [Button::RightShoulder as usize]);
        let tilt = joystick.sensor_data(Sensor::Accelerometer);
        assert_eq!(tilt, Some([GRAVITY, 0.0, 0.0]));

        capabilities[2] = 0x27;
        device.set_feature(&capabilities);
        let found = start(&hori, &device).unwrap();
        assert_eq!(found.kind, Some(GamepadKind::Ps4));
        // Mice and the like of the same companies are not asked, nor are
        // controllers that are known to be others.
        let switch = HidInfo {
            product_id: 0x00c1,
            ..hori
        };
        assert!(!is_supported(&switch));
    }

    #[test]
    fn dongles_repeat_themselves_without_a_controller() {
        let nacon = HidInfo {
            vendor_id: VENDOR_NACON_ALT,
            product_id: NACON_REVOLUTION_5_PRO_PS5_WIRELESS,
            ..Default::default()
        };
        let device = FakeDevice::default();
        let mut driver = start(&nacon, &device).unwrap().driver;
        let mut joystick = driver.joystick();
        let mut update = |clock: Option<u8>, seconds: u64| {
            if let Some(clock) = clock {
                device.push(&ps5(&[(12, &[clock])]));
            }
            let now = Duration::from_secs(seconds);
            driver.update(&device, &mut joystick, now).unwrap();
            driver.is_connected()
        };
        assert!(!update(Some(1), 0));
        assert!(!update(Some(1), 1));
        assert!(update(Some(2), 2));
        assert!(update(Some(3), 3));
        assert!(update(Some(3), 3));
        assert!(!update(Some(3), 4));
        assert!(update(Some(4), 5));
    }

    #[test]
    fn silence_is_broken_over_bluetooth() {
        let device = FakeDevice::default();
        let mut enhanced = vec![0; 78];
        enhanced[0] = 0x11;
        device.push(&enhanced);
        let bluetooth = start(&info(DS4, Bus::Bluetooth), &device).unwrap();
        assert_eq!(bluetooth.serial.as_deref(), Some("a1-b2-c3-d4-e5-f6"));
        let mut driver = bluetooth.driver;
        let mut joystick = driver.joystick();
        for (milliseconds, count) in [(0, 0), (499, 0), (500, 1), (999, 0), (1000, 1)] {
            let now = Duration::from_millis(milliseconds);
            driver.update(&device, &mut joystick, now).unwrap();
            assert_eq!(driver.take_reports().len(), count, "{milliseconds}");
        }
    }

    #[test]
    fn strange_reports_do_no_harm() {
        for product_id in [DS4, DS5, DS4_DONGLE] {
            for bus in [Bus::Usb, Bus::Bluetooth] {
                let device = FakeDevice::default();
                device.set_feature(&[0xff; 40]);
                let mut driver = start(&info(product_id, bus), &device).unwrap().driver;
                driver.open(&device, 9);
                let mut joystick = driver.joystick();
                joystick.enable_sensor(Sensor::Gyroscope, true);
                driver.set_sensors_enabled(&device, true).unwrap();
                for id in [1, 0x11, 0x31, 0xff] {
                    for len in 1..=128 {
                        for byte in [0, 0xff] {
                            let mut report = vec![byte; len];
                            report[0] = id;
                            device.push(&report);
                            if len > 4 {
                                device.push(&with_checksum(report, 0xa1));
                            }
                        }
                    }
                }
                driver
                    .update(&device, &mut joystick, Duration::ZERO)
                    .unwrap();
            }
        }
    }

    #[test]
    fn fingers_on_the_touchpad() {
        // The first one at 960 and 460, the second one is not there.
        let touches = [0x05, 0xc0, 0xc3, 0x1c, 0x80, 0, 0, 0];
        for (id, report, height) in [
            (DS4, ps4(&[(35, &touches)]), 920.0),
            (DS5, ps5(&[(33, &touches)]), 1070.0),
        ] {
            let (joystick, _) = read(&info(id, Bus::Usb), &[report]);
            let [first, second] = joystick.touchpads()[0][..] else {
                panic!("not two fingers");
            };
            assert!(first.is_down && !second.is_down);
            let position = (first.x, first.y, first.pressure);
            assert_eq!(position, (0.5, 460.0 / height, 1.0));
        }
    }

    #[test]
    fn colors_and_raw_effects() {
        let device = FakeDevice::default();
        let mut driver = start(&info(DS4, Bus::Usb), &device).unwrap().driver;
        driver.open(&device, 1);
        driver.take_reports();
        assert!(driver.can_set_light());
        driver.set_light(&device, [1, 2, 3]).unwrap();
        // The color stays when the player changes.
        driver.set_player(&device, 2);
        for report in driver.take_reports() {
            assert_eq!(report[..9], [5, 2, 0, 0, 0, 0, 1, 2, 3]);
        }
        driver.send_effect(&device, &[9; 100]).unwrap();
        let reports = driver.take_reports();
        assert_eq!(reports[0][..5], [5, 3, 0, 0, 9]);
        assert_eq!(reports[0].len(), 32);

        let mut driver = start(&info(DS5, Bus::Usb), &device).unwrap().driver;
        driver.set_light(&device, [1, 2, 3]).unwrap();
        let reports = driver.take_reports();
        assert_eq!(reports[0][..3], [2, 0, 0x04]);
        assert_eq!(reports[0][45..48], [1, 2, 3]);

        let bluetooth = info(DS5, Bus::Bluetooth);
        let mut driver = start(&bluetooth, &device).unwrap().driver;
        driver.send_effect(&device, &[4, 5, 6]).unwrap();
        let report = driver.take_reports().remove(0);
        assert_eq!(report[..7], [0x31, 0, 0x10, 4, 5, 6, 0]);
        assert_eq!(report, with_checksum(report.clone(), 0xa2));
    }
}
