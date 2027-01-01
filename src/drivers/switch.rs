//! Controllers for the Nintendo Switch and those of Nintendo's online service,
//! translated from SDL's `SDL_hidapi_switch.c`.
//!
//! A Joy-Con is a small gamepad of its own, held sideways, or half a gamepad
//! together with another one, see `gamepad::pair`.
//!
//! Over Bluetooth, controllers start with simple reports. They are told to send
//! full ones when a program wants their sensors, until it ends. Joy-Cons need
//! that always.

use std::io;
use std::time::Duration;

use super::{Driver, Start, hat_from_clock, remap};
use crate::Instant;
use crate::hid::{Bus, HidDevice, HidInfo, PACKET_LENGTH};
use crate::ids::*;
use crate::joystick::{Joystick, hat};
use crate::models;
use crate::names;
use crate::types::{Axis, Battery, Button, GamepadKind, PowerState, Sensor};

const REPORT_REPLY: u8 = 0x21;
const REPORT_FULL: u8 = 0x30;
const REPORT_FULL_AND_MCU: u8 = 0x31;
const REPORT_SIMPLE: u8 = 0x3f;
const REPORT_USB_REPLY: u8 = 0x81;

const OUTPUT_COMMAND: u8 = 0x01;
const OUTPUT_RUMBLE: u8 = 0x10;
const OUTPUT_USB: u8 = 0x80;
const OUTPUT_LENGTH: usize = 49;

const COMMAND_DEVICE_INFO: u8 = 0x02;
const COMMAND_INPUT_MODE: u8 = 0x03;
const COMMAND_READ_FLASH: u8 = 0x10;
const COMMAND_PLAYER_LIGHTS: u8 = 0x30;
const COMMAND_HOME_LIGHT: u8 = 0x38;
const COMMAND_ENABLE_IMU: u8 = 0x40;
const COMMAND_ENABLE_VIBRATION: u8 = 0x48;

const USB_STATUS: u8 = 0x01;
const USB_HANDSHAKE: u8 = 0x02;
const USB_HIGH_SPEED: u8 = 0x03;
const USB_FORCE: u8 = 0x04;

/// Where the calibration is in the controller's memory, and its length.
const STICKS_OF_FACTORY: (u32, u8) = (0x603d, 18);
const STICKS_OF_USER: (u32, u8) = (0x8010, 22);
const IMU_OF_FACTORY: (u32, u8) = (0x6020, 24);
const IMU_OF_USER: (u32, u8) = (0x8026, 20);
/// What user calibration starts with.
const MAGIC: [u8; 2] = [0xb2, 0xa1];

/// How long to wait for an answer. Most take about 30 ms.
const REPLY_TIMEOUT: Duration = Duration::from_millis(100);
/// More rumble than this can turn the controller off.
const RUMBLE_INTERVAL: Duration = Duration::from_millis(30);
/// The controller stops to rumble by itself.
const RUMBLE_RESEND: Duration = Duration::from_millis(50);
const USB_SILENCE: Duration = Duration::from_millis(100);
const BLUETOOTH_SILENCE: Duration = Duration::from_secs(3);
const IMU_RESET_INTERVAL: Duration = Duration::from_secs(3);
const GRAVITY: f32 = 9.80665;

/// The buttons of the joystick from 11 on. Joy-Cons have two more on the rail,
/// which are paddles, and so are those that they don't use in this position.
const SHARE: usize = 11;
const RIGHT_PADDLE_1: usize = 12;
const LEFT_PADDLE_1: usize = 13;
const RIGHT_PADDLE_2: usize = 14;
const LEFT_PADDLE_2: usize = 15;
const BUTTON_COUNT: usize = 16;

const PLAYER_LIGHTS: [u8; 8] = [0x1, 0x3, 0x7, 0xf, 0x9, 0x5, 0xd, 0x6];

/// What the controller says that it is. The numbers are Nintendo's.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
enum Model {
    Unknown = 0,
    JoyConLeft = 1,
    JoyConRight = 2,
    Pro = 3,
    /// One of another company.
    Licensed = 6,
    FamicomLeft = 7,
    FamicomRight = 8,
    NesLeft = 9,
    NesRight = 10,
    Snes = 11,
    N64 = 12,
    Genesis = 13,
    /// One that SDL has no name for.
    Other = 0xff,
}

impl Model {
    fn new(number: u8, info: &HidInfo) -> Self {
        match number {
            // A free place in the grip.
            0 if info.product_id == SWITCH_JOYCON_GRIP => match info.interface {
                Some(1) => Self::JoyConLeft,
                _ => Self::JoyConRight,
            },
            0 => Self::Unknown,
            1 => Self::JoyConLeft,
            2 => Self::JoyConRight,
            // It says so with a cable.
            3 if info.product_id == N64_CONTROLLER => Self::N64,
            3 => Self::Pro,
            6 => Self::Licensed,
            7 => Self::FamicomLeft,
            8 => Self::FamicomRight,
            9 => Self::NesLeft,
            10 => Self::NesRight,
            11 => Self::Snes,
            12 => Self::N64,
            13 => Self::Genesis,
            _ => Self::Other,
        }
    }

    fn is_joycon(self) -> bool {
        matches!(self, Self::JoyConLeft | Self::JoyConRight)
    }

    /// Whether it is one for Nintendo's old games.
    fn is_classic(self) -> bool {
        (Self::FamicomLeft as u8..=Self::Genesis as u8).contains(&(self as u8))
    }

    fn name(self) -> Option<&'static str> {
        Some(match self {
            Self::JoyConLeft => "Nintendo Switch Joy-Con (L)",
            Self::JoyConRight => "Nintendo Switch Joy-Con (R)",
            Self::Pro | Self::Licensed => "Nintendo Switch Pro Controller",
            Self::FamicomLeft => "Nintendo Family Computer Controller (1)",
            Self::FamicomRight => "Nintendo Family Computer Controller (2)",
            Self::NesLeft => "Nintendo NES Controller (L)",
            Self::NesRight => "Nintendo NES Controller (R)",
            Self::Snes => "Nintendo SNES Controller",
            Self::N64 => "Nintendo N64 Controller",
            Self::Genesis => "Nintendo SEGA Genesis Controller",
            Self::Unknown | Self::Other => return None,
        })
    }

    fn kind(self) -> Option<GamepadKind> {
        match self {
            Self::JoyConLeft => Some(GamepadKind::JoyConLeft),
            Self::JoyConRight => Some(GamepadKind::JoyConRight),
            Self::Pro | Self::Licensed => Some(GamepadKind::SwitchPro),
            Self::Unknown => None,
            _ => Some(GamepadKind::Standard),
        }
    }

    fn product_id(self) -> Option<u16> {
        match self {
            Self::JoyConLeft => Some(SWITCH_JOYCON_LEFT),
            Self::JoyConRight => Some(SWITCH_JOYCON_RIGHT),
            Self::Pro | Self::Licensed => Some(SWITCH_PRO),
            Self::Snes => Some(SNES_CONTROLLER),
            Self::N64 => Some(N64_CONTROLLER),
            Self::Genesis => Some(GENESIS_CONTROLLER),
            _ => None,
        }
    }
}

pub(super) fn is_supported(info: &HidInfo) -> bool {
    let (vendor_id, product_id) = (info.vendor_id, info.product_id);
    if vendor_id == VENDOR_NINTENDO {
        return matches!(
            product_id,
            SWITCH_PRO
                | SWITCH_JOYCON_LEFT
                | SWITCH_JOYCON_RIGHT
                | SWITCH_JOYCON_GRIP
                | SNES_CONTROLLER
                | N64_CONTROLLER
                | GENESIS_CONTROLLER
        );
    }
    let kind = models::find(vendor_id, product_id).map(|(kind, _)| kind);
    kind == Some(GamepadKind::SwitchPro)
        // This is an Xbox controller for its driver.
        && (vendor_id, product_id) != HORIPAD_S
        // This has the name only with a cable, where it doesn't answer.
        && names::device_name(vendor_id, product_id, &info.manufacturer, &info.product)
            != "HORI Wireless Switch Pad"
}

/// The range of one direction of a stick.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Range {
    center: i32,
    min: i32,
    max: i32,
}

impl Range {
    const SIMPLE: Self = Self {
        center: 0,
        min: -16384,
        max: 16383,
    };

    /// From a calibration, whose limits count from the center. 0xfff is none.
    fn new(center: u16, below: u16, above: u16) -> Self {
        let or = |value: u16, other: i32| match value {
            0xfff => other,
            value => value.into(),
        };
        let center = or(center, 2048);
        let default = (center as f32 * 0.7) as i32;
        Self {
            center,
            // It grows to what the stick really reaches.
            min: -((or(below, default) as f32 * 0.7) as i32),
            max: (or(above, default) as f32 * 0.7) as i32,
        }
    }

    /// `ApplyStickCalibration`.
    fn apply(&mut self, value: i32) -> i16 {
        let value = value - self.center;
        self.min = self.min.min(value);
        self.max = self.max.max(value);
        let (from, to) = if value >= 0 {
            ((0.0, self.max as f32), (0.0, 32767.0))
        } else {
            ((self.min as f32, 0.0), (-32768.0, 0.0))
        };
        remap(value as f32, from, to) as i16
    }
}

/// Two numbers of 12 bits.
fn pair(data: &[u8]) -> [u16; 2] {
    let [a, b, c] = [data[0], data[1], data[2]].map(u16::from);
    [a | (b & 0x0f) << 8, b >> 4 | c << 4]
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct ImuScale {
    acceleration: [f32; 3],
    gyroscope: [f32; 3],
    /// What the gyroscope has at rest.
    offset: [i16; 3],
}

impl Default for ImuScale {
    fn default() -> Self {
        Self {
            acceleration: [GRAVITY / 4096.0; 3],
            gyroscope: [1f32.to_radians() / 14.2842; 3],
            offset: [0; 3],
        }
    }
}

fn values<const N: usize>(data: &[u8]) -> [i16; N] {
    std::array::from_fn(|index| i16::from_le_bytes([data[index * 2], data[index * 2 + 1]]))
}

type Report = [u8; PACKET_LENGTH];

struct Switch {
    model: Model,
    is_nintendo: bool,
    is_bluetooth: bool,
    /// Whether it only sends reports, and takes none.
    is_input_only: bool,
    is_grip: bool,
    has_sensors: bool,
    has_home_light: bool,
    /// Whether the buttons are where their labels say, instead of in the same
    /// place on all controllers.
    has_other_faces: bool,
    is_connected: bool,
    /// Whether this is a Joy-Con that is half a gamepad.
    is_paired: bool,
    /// Only for half a gamepad.
    battery: Option<Battery>,
    attempts: usize,

    /// The kind of reports that the controller had at the start.
    initial_mode: Option<u8>,
    mode: Option<u8>,
    /// Whether simple reports are not enough.
    is_enhanced: bool,
    command_number: u8,
    neutral_rumble: [u8; 4],
    /// What the left and the right motor do.
    rumble: [[u8; 4]; 2],

    sticks: [[Range; 2]; 2],
    simple_sticks: [[Range; 2]; 2],
    imu_scale: ImuScale,
    has_sensors_on: bool,
    has_sensor_data: bool,
    imu_reset_at: Duration,
    /// How many samples have come since when.
    samples: (u32, Option<Duration>),
    sample_interval: Duration,
    sensor_time: Duration,
    last_input: Option<Duration>,
}

/// `HasHomeLED`. Some controllers without the light turn themselves off when it
/// is set.
fn has_home_light(ids: (u16, u16), model: Model) -> bool {
    const POWER_A: (u16, u16) = (0, 0);
    const HORI_WIRELESS_PAD: (u16, u16) = (0x0f0d, 0x00f6);
    ![POWER_A, HORI_WIRELESS_PAD].contains(&ids)
        && !matches!(model, Model::Unknown | Model::Licensed)
        && (ids.0 != VENDOR_NINTENDO || model == Model::Pro || model.is_joycon())
}

/// `HIDAPI_DriverSwitch_InitDevice`.
pub(super) fn start(info: &HidInfo, device: &dyn HidDevice) -> Option<Start> {
    let ids = (info.vendor_id, info.product_id);
    let is_gamecube = SWITCH_GAMECUBE_STYLE.contains(&ids);
    let is_n64 = ids == (VENDOR_NINTENDO, N64_CONTROLLER);
    // The first value makes 8BitDo's 64 rumble, the second one confuses the
    // KingKong 2 Pro.
    let neutral_rumble = if is_n64 {
        [0x00, 0x00, 0x01, 0x40]
    } else {
        [0x00, 0x01, 0x40, 0x40]
    };
    let mut driver = Switch {
        model: Model::Unknown,
        is_nintendo: info.vendor_id == VENDOR_NINTENDO,
        is_bluetooth: info.bus == Bus::Bluetooth,
        is_input_only: SWITCH_INPUT_ONLY.contains(&ids),
        is_grip: ids == (VENDOR_NINTENDO, SWITCH_JOYCON_GRIP),
        has_sensors: false,
        has_home_light: false,
        has_other_faces: is_gamecube,
        is_connected: true,
        is_paired: false,
        battery: None,
        attempts: 5,
        initial_mode: None,
        mode: None,
        is_enhanced: false,
        command_number: 0,
        neutral_rumble,
        rumble: [neutral_rumble; 2],
        sticks: [[Range::new(0xfff, 0xfff, 0xfff); 2]; 2],
        simple_sticks: [[Range::SIMPLE; 2]; 2],
        imu_scale: ImuScale::default(),
        has_sensors_on: false,
        has_sensor_data: false,
        imu_reset_at: Duration::ZERO,
        samples: (0, None),
        sample_interval: Duration::from_millis(5),
        sensor_time: Duration::ZERO,
        last_input: None,
    };
    if driver.is_input_only {
        return Some(Start {
            driver: Box::new(driver),
            name: None,
            serial: None,
            kind: is_gamecube.then_some(GamepadKind::GameCube),
            ids: None,
            guid_type: 0,
            guid_version: None,
            mapping: None,
        });
    }

    if driver.is_grip {
        driver.attempts = 20;
    }
    let mut serial = None;
    let mut has_answered = false;
    match driver.read_device_info(info, device) {
        Ok((model, address)) => {
            driver.model = model;
            has_answered = true;
            if address != [0; 6] {
                let parts = address.map(|byte| format!("{byte:02x}"));
                serial = Some(parts.join("-"));
            }
        }
        Err(err) => {
            log::debug!("a Switch controller doesn't tell what it is: {err}");
            // The others need not wait so long then.
            driver.attempts = 1;
        }
    }
    if cfg!(target_os = "macos") {
        // The system has to finish its own talk with the controller.
        std::thread::sleep(Duration::from_millis(250));
    }
    if !driver.is_bluetooth
        && let Err(err) = driver.set_up_usb(device)
    {
        // Some only charge with a cable.
        log::debug!("could not set up a Switch controller: {err}");
        return None;
    }
    if driver.model == Model::Unknown && driver.is_nintendo {
        driver.model = match info.product_id {
            SWITCH_JOYCON_LEFT => Model::JoyConLeft,
            SWITCH_JOYCON_RIGHT => Model::JoyConRight,
            SWITCH_PRO => Model::Pro,
            _ => Model::Unknown,
        };
    }
    let model = driver.model;
    driver.has_sensors = !model.is_classic() && ids != PDP_REALMZ_WIRELESS;
    driver.has_home_light = has_home_light(ids, model);
    driver.has_other_faces |= model.is_classic() && model != Model::Snes;
    let product_id = model.product_id().filter(|_| has_answered);
    Some(Start {
        driver: Box::new(driver),
        name: model.name(),
        serial,
        kind: model.kind(),
        ids: product_id.map(|product_id| (VENDOR_NINTENDO, product_id)),
        guid_type: model as u8,
        guid_version: None,
        mapping: None,
    })
}

impl Switch {
    /// Reads until a report fits.
    fn read_reply(
        &mut self,
        device: &dyn HidDevice,
        is_reply: impl Fn(&Report) -> bool,
    ) -> io::Result<Report> {
        let end = Instant::now() + REPLY_TIMEOUT;
        loop {
            let mut data = [0; PACKET_LENGTH];
            let timeout = end.saturating_duration_since(Instant::now());
            if device.read(&mut data, timeout)? == 0 {
                return Err(io::ErrorKind::TimedOut.into());
            }
            self.guess_initial_mode(data[0]);
            if is_reply(&data) {
                return Ok(data);
            }
            if timeout.is_zero() {
                return Err(io::ErrorKind::TimedOut.into());
            }
        }
    }

    fn guess_initial_mode(&mut self, id: u8) {
        if self.initial_mode.is_none()
            && matches!(id, REPORT_FULL | REPORT_FULL_AND_MCU | REPORT_SIMPLE)
        {
            self.initial_mode = Some(id);
        }
    }

    /// Makes a report as long as the controller wants it.
    fn padded(&self, data: &[u8]) -> Vec<u8> {
        let mut data = data.to_vec();
        data.resize(
            if self.is_bluetooth {
                OUTPUT_LENGTH
            } else {
                PACKET_LENGTH
            },
            0,
        );
        data
    }

    fn next_number(&mut self) -> u8 {
        let number = self.command_number;
        self.command_number = (number + 1) & 0x0f;
        number
    }

    fn rumble_report(&mut self) -> Vec<u8> {
        let mut report = vec![OUTPUT_RUMBLE, self.next_number()];
        report.extend(self.rumble.as_flattened());
        self.padded(&report)
    }

    fn command_report(&mut self, command: u8, data: &[u8]) -> Vec<u8> {
        let mut report = vec![OUTPUT_COMMAND, self.next_number()];
        report.extend(self.rumble.as_flattened());
        report.push(command);
        report.extend(data);
        self.padded(&report)
    }

    /// `WriteSubcommand`, with the answer from its data on.
    fn send(&mut self, device: &dyn HidDevice, command: u8, data: &[u8]) -> io::Result<Report> {
        let mut result = Err(io::ErrorKind::TimedOut.into());
        for _ in 0..self.attempts {
            let report = self.command_report(command, data);
            result = device.write(&report).and_then(|()| {
                self.read_reply(device, |reply| {
                    reply[0] == REPORT_REPLY
                        && reply[13] & 0x80 != 0
                        && reply[14] == command
                        // An answer about another address is an old one.
                        && (command != COMMAND_READ_FLASH
                            || data.len() < 5
                            || (reply[15..19] == data[..4] && reply[19] >= data[4]))
                })
            });
            if result.is_ok() {
                break;
            }
        }
        result
    }

    fn read_flash(
        &mut self,
        device: &dyn HidDevice,
        (address, len): (u32, u8),
    ) -> io::Result<Vec<u8>> {
        let mut request = address.to_le_bytes().to_vec();
        request.push(len);
        let reply = self.send(device, COMMAND_READ_FLASH, &request)?;
        Ok(reply[20..][..len.into()].to_vec())
    }

    /// `WriteProprietary`.
    fn send_usb(&mut self, device: &dyn HidDevice, command: u8) -> io::Result<Report> {
        let mut result = Err(io::ErrorKind::TimedOut.into());
        for _ in 0..self.attempts {
            result = self.send_usb_once(device, command).and_then(|()| {
                self.read_reply(device, |reply| reply[..2] == [REPORT_USB_REPLY, command])
            });
            if result.is_ok() {
                break;
            }
        }
        result
    }

    /// The same for commands without an answer.
    fn send_usb_once(&self, device: &dyn HidDevice, command: u8) -> io::Result<()> {
        device.write(&self.padded(&[OUTPUT_USB, command]))
    }

    /// `BReadDeviceInfo`. Returns the Bluetooth address too.
    fn read_device_info(
        &mut self,
        info: &HidInfo,
        device: &dyn HidDevice,
    ) -> io::Result<(Model, [u8; 6])> {
        let (number, address) = if self.is_bluetooth {
            let reply = self.send(device, COMMAND_DEVICE_INFO, &[])?;
            (reply[17], std::array::from_fn(|index| reply[19 + index]))
        } else {
            let reply = self.send_usb(device, USB_STATUS)?;
            (reply[3], std::array::from_fn(|index| reply[9 - index]))
        };
        Ok((Model::new(number, info), address))
    }

    /// `BTrySetupUSB`.
    fn set_up_usb(&mut self, device: &dyn HidDevice) -> io::Result<()> {
        self.send_usb(device, USB_HANDSHAKE)?;
        // Some of 8BitDo's controllers don't answer to this, and the right
        // Joy-Con in the grip not to the next one.
        for command in [USB_HIGH_SPEED, USB_HANDSHAKE] {
            if let Err(err) = self.send_usb(device, command) {
                log::debug!("no answer to USB command {command}: {err}");
            }
        }
        self.send_usb_once(device, USB_FORCE)
    }

    /// `LoadStickCalibration`.
    fn load_sticks(&mut self, device: &dyn HidDevice) {
        let user = self.read_flash(device, STICKS_OF_USER).unwrap_or_default();
        let [mut left, mut right] = [0, 11].map(|start| {
            let data = user.get(start..start + 11)?;
            data.starts_with(&MAGIC).then(|| data[2..].to_vec())
        });
        if (left.is_none() || right.is_none())
            && let Ok(factory) = self.read_flash(device, STICKS_OF_FACTORY)
        {
            left.get_or_insert_with(|| factory[..9].to_vec());
            right.get_or_insert_with(|| factory[9..].to_vec());
        }
        let parts = |data: Option<Vec<u8>>| {
            let data = data.unwrap_or_else(|| vec![0xff; 9]);
            [pair(&data), pair(&data[3..]), pair(&data[6..])]
        };
        // The order is not the same.
        let [above, center, below] = parts(left);
        self.sticks[0] = [0, 1].map(|axis| Range::new(center[axis], below[axis], above[axis]));
        let [center, below, above] = parts(right);
        self.sticks[1] = [0, 1].map(|axis| Range::new(center[axis], below[axis], above[axis]));
        self.simple_sticks = [[Range::SIMPLE; 2]; 2];
    }

    /// `LoadIMUCalibration`.
    fn load_imu(&mut self, device: &dyn HidDevice) -> Option<ImuScale> {
        let factory = self.read_flash(device, IMU_OF_FACTORY).ok()?;
        let [mut rest, full, mut offset, full_speed]: [[i16; 3]; 4] =
            [0, 6, 12, 18].map(|start| values(&factory[start..]));
        if let Ok(user) = self.read_flash(device, IMU_OF_USER)
            && user.starts_with(&MAGIC)
        {
            rest = values(&user[2..]);
            offset = values(&user[14..]);
        }
        let scale = |top: f32, full: [i16; 3], rest: [i16; 3]| -> [f32; 3] {
            std::array::from_fn(|axis| top / (f32::from(full[axis]) - f32::from(rest[axis])))
        };
        let is_good =
            (0..3).all(|axis| full[axis] != rest[axis] && full_speed[axis] != offset[axis]);
        is_good.then(|| ImuScale {
            acceleration: scale(4.0 * GRAVITY, full, rest),
            gyroscope: scale(936f32.to_radians(), full_speed, offset),
            offset,
        })
    }

    /// `UpdateInputMode`.
    fn update_mode(&mut self, device: &dyn HidDevice) -> io::Result<()> {
        let is_simple = match self.initial_mode {
            Some(mode) => mode == REPORT_SIMPLE,
            None => self.is_bluetooth || self.has_sensors_on,
        };
        // With a cable the simple ones are none at all, and in them a
        // Joy-Con's stick has only eight directions.
        let needs_full = self.is_enhanced
            || self.has_sensors_on
            || !self.is_bluetooth
            || (self.is_nintendo && self.model.is_joycon());
        let mode = match self.initial_mode {
            _ if is_simple && needs_full => REPORT_FULL,
            Some(mode) => mode,
            None if self.is_bluetooth => REPORT_SIMPLE,
            None => REPORT_FULL,
        };
        self.set_mode(device, mode)
    }

    fn set_mode(&mut self, device: &dyn HidDevice, mode: u8) -> io::Result<()> {
        if self.mode != Some(mode) {
            self.mode = Some(mode);
            self.send(device, COMMAND_INPUT_MODE, &[mode])?;
        }
        Ok(())
    }

    fn send_buttons(&self, joystick: &mut Joystick, data: &[u8], buttons: &[(usize, u8, usize)]) {
        const SOUTH: usize = Button::South as usize;
        const EAST: usize = Button::East as usize;
        const WEST: usize = Button::West as usize;
        const NORTH: usize = Button::North as usize;
        for &(byte, mask, button) in buttons {
            let button = match button {
                SOUTH if self.has_other_faces => EAST,
                EAST if self.has_other_faces => SOUTH,
                WEST if self.has_other_faces => NORTH,
                NORTH if self.has_other_faces => WEST,
                button => button,
            };
            joystick.send_button(button, data[byte] & mask != 0);
        }
    }

    /// `HandleInputOnlyControllerState`.
    fn handle_input_only(&self, joystick: &mut Joystick, data: &[u8]) {
        const BUTTONS: [(usize, u8, usize); 12] = [
            (0, 0x01, Button::West as usize),
            (0, 0x02, Button::South as usize),
            (0, 0x04, Button::East as usize),
            (0, 0x08, Button::North as usize),
            (0, 0x10, Button::LeftShoulder as usize),
            (0, 0x20, Button::RightShoulder as usize),
            (1, 0x01, Button::Back as usize),
            (1, 0x02, Button::Start as usize),
            (1, 0x04, Button::LeftStick as usize),
            (1, 0x08, Button::RightStick as usize),
            (1, 0x10, Button::Guide as usize),
            (1, 0x20, SHARE),
        ];
        self.send_buttons(joystick, data, &BUTTONS);
        joystick.send_hat(0, hat_from_clock(data[2]));
        send_triggers(joystick, data[0] & 0x40 != 0, data[0] & 0x80 != 0);
        for (axis, &value) in STICKS.into_iter().zip(&data[3..]) {
            joystick.send_axis(axis, (i32::from(value) * 257 - 32768) as i16);
        }
    }

    /// `HandleSimpleControllerState`.
    fn handle_simple(&mut self, joystick: &mut Joystick, data: &[u8]) {
        const COMMON: [(usize, u8, usize); 6] = [
            (0, 0x01, Button::South as usize),
            (0, 0x02, Button::East as usize),
            (0, 0x04, Button::West as usize),
            (0, 0x08, Button::North as usize),
            (0, 0x10, Button::LeftShoulder as usize),
            (0, 0x20, Button::RightShoulder as usize),
        ];
        const PRO: [(usize, u8, usize); 6] = [
            (1, 0x01, Button::Back as usize),
            (1, 0x02, Button::Start as usize),
            (1, 0x04, Button::LeftStick as usize),
            (1, 0x08, Button::RightStick as usize),
            (1, 0x10, Button::Guide as usize),
            (1, 0x20, SHARE),
        ];
        const LEFT: [(usize, u8, usize); 5] = [
            (1, 0x01, Button::Start as usize),
            (1, 0x04, Button::LeftStick as usize),
            (1, 0x20, Button::Guide as usize),
            (1, 0x40, LEFT_PADDLE_1),
            (1, 0x80, LEFT_PADDLE_2),
        ];
        const RIGHT: [(usize, u8, usize); 6] = [
            (1, 0x02, Button::Start as usize),
            (1, 0x08, Button::LeftStick as usize),
            (1, 0x10, Button::Guide as usize),
            (1, 0x20, SHARE),
            (1, 0x40, RIGHT_PADDLE_1),
            (1, 0x80, RIGHT_PADDLE_2),
        ];
        let direction = hat_from_clock(data[2]);
        if self.is_paired {
            self.handle_simple_half(joystick, data, direction);
            return;
        }
        self.send_buttons(joystick, data, &COMMON);
        if self.model.is_joycon() {
            let is_left = self.model == Model::JoyConLeft;
            self.send_buttons(joystick, data, if is_left { &LEFT } else { &RIGHT });
            let x = axis_from_hat(direction, hat::LEFT, hat::RIGHT);
            let y = axis_from_hat(direction, hat::UP, hat::DOWN);
            joystick.send_axis(Axis::LeftX as usize, x);
            joystick.send_axis(Axis::LeftY as usize, y);
            return;
        }
        self.send_buttons(joystick, data, &PRO);
        joystick.send_hat(0, direction);
        let is_right_down = data[0] & 0x80 != 0 || data[1] & 0x80 != 0;
        send_triggers(joystick, data[0] & 0x40 != 0, is_right_down);
        let ranges = self.simple_sticks.as_flattened_mut();
        for ((axis, range), value) in STICKS.into_iter().zip(ranges).zip(values::<4>(&data[3..])) {
            // 0x8000 is the center.
            joystick.send_axis(axis, range.apply(value.wrapping_add(i16::MIN).into()));
        }
    }

    /// `HandleCombinedSimpleControllerStateL` and `R`. The directions are still
    /// those of a Joy-Con that is held sideways.
    fn handle_simple_half(&self, joystick: &mut Joystick, data: &[u8], direction: u8) {
        const LEFT: [(usize, u8, usize); 6] = [
            (0, 0x10, LEFT_PADDLE_1),
            (0, 0x20, LEFT_PADDLE_2),
            (1, 0x01, Button::Back as usize),
            (1, 0x04, Button::LeftStick as usize),
            (1, 0x20, SHARE),
            (1, 0x40, Button::LeftShoulder as usize),
        ];
        const RIGHT: [(usize, u8, usize); 10] = [
            (0, 0x01, Button::East as usize),
            (0, 0x02, Button::North as usize),
            (0, 0x04, Button::South as usize),
            (0, 0x08, Button::West as usize),
            (0, 0x10, RIGHT_PADDLE_2),
            (0, 0x20, RIGHT_PADDLE_1),
            (1, 0x02, Button::Start as usize),
            (1, 0x08, Button::RightStick as usize),
            (1, 0x10, Button::Guide as usize),
            (1, 0x40, Button::RightShoulder as usize),
        ];
        const HATS: [(u8, u8); 4] = [
            (0x01, hat::LEFT),
            (0x02, hat::DOWN),
            (0x04, hat::UP),
            (0x08, hat::RIGHT),
        ];
        let is_trigger_down = data[1] & 0x80 != 0;
        if self.model == Model::JoyConLeft {
            self.send_buttons(joystick, data, &LEFT);
            joystick.send_hat(0, hat_from_bits(data[0], &HATS));
            send_trigger(joystick, Axis::LeftTrigger, is_trigger_down);
            let x = axis_from_hat(direction, hat::DOWN, hat::UP);
            let y = axis_from_hat(direction, hat::LEFT, hat::RIGHT);
            joystick.send_axis(Axis::LeftX as usize, x);
            joystick.send_axis(Axis::LeftY as usize, y);
        } else {
            self.send_buttons(joystick, data, &RIGHT);
            send_trigger(joystick, Axis::RightTrigger, is_trigger_down);
            let x = axis_from_hat(direction, hat::UP, hat::DOWN);
            let y = axis_from_hat(direction, hat::RIGHT, hat::LEFT);
            joystick.send_axis(Axis::RightX as usize, x);
            joystick.send_axis(Axis::RightY as usize, y);
        }
    }

    /// `HandleFullControllerState`.
    fn handle_full(
        &mut self,
        device: &dyn HidDevice,
        joystick: &mut Joystick,
        data: &[u8],
        now: Duration,
    ) {
        const PRO: [(usize, u8, usize); 12] = [
            (2, 0x01, Button::West as usize),
            (2, 0x02, Button::North as usize),
            (2, 0x04, Button::South as usize),
            (2, 0x08, Button::East as usize),
            (2, 0x40, Button::RightShoulder as usize),
            (3, 0x01, Button::Back as usize),
            (3, 0x02, Button::Start as usize),
            (3, 0x04, Button::RightStick as usize),
            (3, 0x08, Button::LeftStick as usize),
            (3, 0x10, Button::Guide as usize),
            (3, 0x20, SHARE),
            (4, 0x40, Button::LeftShoulder as usize),
        ];
        const LEFT: [(usize, u8, usize); 11] = [
            (3, 0x01, Button::Start as usize),
            (3, 0x08, Button::LeftStick as usize),
            (3, 0x20, Button::Guide as usize),
            (4, 0x01, Button::East as usize),
            (4, 0x02, Button::West as usize),
            (4, 0x04, Button::North as usize),
            (4, 0x08, Button::South as usize),
            (4, 0x10, Button::RightShoulder as usize),
            (4, 0x20, Button::LeftShoulder as usize),
            (4, 0x40, LEFT_PADDLE_1),
            (4, 0x80, LEFT_PADDLE_2),
        ];
        const RIGHT: [(usize, u8, usize); 11] = [
            (2, 0x01, Button::North as usize),
            (2, 0x02, Button::East as usize),
            (2, 0x04, Button::West as usize),
            (2, 0x08, Button::South as usize),
            (2, 0x10, Button::RightShoulder as usize),
            (2, 0x20, Button::LeftShoulder as usize),
            (2, 0x40, RIGHT_PADDLE_1),
            (2, 0x80, RIGHT_PADDLE_2),
            (3, 0x02, Button::Start as usize),
            (3, 0x04, Button::LeftStick as usize),
            (3, 0x10, Button::Guide as usize),
        ];
        const LEFT_HALF: [(usize, u8, usize); 6] = [
            (3, 0x01, Button::Back as usize),
            (3, 0x08, Button::LeftStick as usize),
            (3, 0x20, SHARE),
            (4, 0x10, LEFT_PADDLE_2),
            (4, 0x20, LEFT_PADDLE_1),
            (4, 0x40, Button::LeftShoulder as usize),
        ];
        const RIGHT_HALF: [(usize, u8, usize); 10] = [
            (2, 0x01, Button::West as usize),
            (2, 0x02, Button::North as usize),
            (2, 0x04, Button::South as usize),
            (2, 0x08, Button::East as usize),
            (2, 0x10, RIGHT_PADDLE_1),
            (2, 0x20, RIGHT_PADDLE_2),
            (2, 0x40, Button::RightShoulder as usize),
            (3, 0x02, Button::Start as usize),
            (3, 0x04, Button::RightStick as usize),
            (3, 0x10, Button::Guide as usize),
        ];
        const HATS: [(u8, u8); 4] = [
            (0x01, hat::DOWN),
            (0x02, hat::UP),
            (0x04, hat::RIGHT),
            (0x08, hat::LEFT),
        ];
        let mut stick = |number: usize| -> [i16; 2] {
            let [x, y] = pair(&data[5 + number * 3..]);
            let [range_x, range_y] = &mut self.sticks[number];
            [range_x.apply(x.into()), range_y.apply(y.into())]
        };
        let (left_x, left_y) = (Axis::LeftX as usize, Axis::LeftY as usize);
        match self.model {
            Model::JoyConLeft if self.is_paired => {
                let [x, y] = stick(0);
                joystick.send_axis(left_x, x);
                joystick.send_axis(left_y, !y);
                self.send_buttons(joystick, data, &LEFT_HALF);
                joystick.send_hat(0, hat_from_bits(data[4], &HATS));
                send_trigger(joystick, Axis::LeftTrigger, data[4] & 0x80 != 0);
            }
            Model::JoyConRight if self.is_paired => {
                let [x, y] = stick(1);
                joystick.send_axis(Axis::RightX as usize, x);
                joystick.send_axis(Axis::RightY as usize, !y);
                self.send_buttons(joystick, data, &RIGHT_HALF);
                send_trigger(joystick, Axis::RightTrigger, data[2] & 0x80 != 0);
            }
            Model::JoyConLeft => {
                let [x, y] = stick(0);
                joystick.send_axis(left_x, !y);
                joystick.send_axis(left_y, !x);
                self.send_buttons(joystick, data, &LEFT);
            }
            Model::JoyConRight => {
                let [x, y] = stick(1);
                joystick.send_axis(left_x, y);
                joystick.send_axis(left_y, x);
                self.send_buttons(joystick, data, &RIGHT);
            }
            _ => {
                let ([left, up], [right, down]) = (stick(0), stick(1));
                for (axis, value) in STICKS.into_iter().zip([left, !up, right, !down]) {
                    joystick.send_axis(axis, value);
                }
                self.send_buttons(joystick, data, &PRO);
                joystick.send_hat(0, hat_from_bits(data[4], &HATS));
                send_triggers(joystick, data[4] & 0x80 != 0, data[2] & 0x80 != 0);
            }
        }

        // From 0 to 8, in steps of 2.
        let level = (data[1] & 0xe0) >> 4;
        let state = match (data[1] & 0x10 != 0, level) {
            (false, _) => PowerState::Discharging,
            (true, 8) => PowerState::Charged,
            (true, _) => PowerState::Charging,
        };
        let percent = (f32::from(level) / 8.0 * 100.0).round().min(100.0) as u8;
        let battery = Battery { state, percent };
        if self.is_paired {
            self.battery = Some(battery);
        } else {
            joystick.send_battery(battery);
        }

        if self.has_sensors_on {
            self.handle_sensors(device, joystick, &data[12..], now);
        }
    }

    /// There are three samples in each report, the newest one first.
    fn handle_sensors(
        &mut self,
        device: &dyn HidDevice,
        joystick: &mut Joystick,
        data: &[u8],
        now: Duration,
    ) {
        const SAMPLE_LENGTH: usize = 12;
        const MEASURED_SAMPLES: u32 = 1000;
        if data[..6].iter().all(|&byte| byte == 0) {
            // Some other program has turned them off.
            if self.has_sensor_data && now >= self.imu_reset_at + IMU_RESET_INTERVAL {
                self.imu_reset_at = now;
                if let Err(err) = self.send(device, COMMAND_ENABLE_IMU, &[1]) {
                    log::debug!("could not turn the sensors on again: {err}");
                }
            }
            return;
        }
        self.has_sensor_data = true;
        let (count, start) = &mut self.samples;
        *count += 3;
        let started_at = *start.get_or_insert(now);
        if *count >= MEASURED_SAMPLES {
            if now > started_at {
                self.sample_interval = (now - started_at) / *count;
            }
            self.samples = (0, Some(now));
        }
        for sample in data[..SAMPLE_LENGTH * 3].chunks(SAMPLE_LENGTH).rev() {
            self.sensor_time += self.sample_interval;
            let raw: [i16; 6] = values(sample);
            let scale = &self.imu_scale;
            let gyroscope = std::array::from_fn(|axis| {
                (f32::from(raw[3 + axis]) - f32::from(scale.offset[axis])) * scale.gyroscope[axis]
            });
            let acceleration =
                std::array::from_fn(|axis| f32::from(raw[axis]) * scale.acceleration[axis]);
            for &(kind, is_gyroscope) in self.sensors() {
                let data = if is_gyroscope {
                    gyroscope
                } else {
                    acceleration
                };
                let data = turned(self.model, self.is_paired, data);
                joystick.send_sensor(kind, self.sensor_time, data);
            }
        }
    }

    /// What the sensors are for programs, and whether each is the gyroscope.
    fn sensors(&self) -> &'static [(Sensor, bool)] {
        const LEFT: [(Sensor, bool); 2] = [
            (Sensor::LeftGyroscope, true),
            (Sensor::LeftAccelerometer, false),
        ];
        // The right Joy-Con has the sensors for games that only want one.
        const RIGHT: [(Sensor, bool); 4] = [
            (Sensor::Gyroscope, true),
            (Sensor::Accelerometer, false),
            (Sensor::RightGyroscope, true),
            (Sensor::RightAccelerometer, false),
        ];
        match self.model {
            _ if !self.has_sensors => &[],
            Model::JoyConLeft if self.is_paired => &LEFT,
            Model::JoyConRight if self.is_paired => &RIGHT,
            _ => &RIGHT[..2],
        }
    }

    /// Does something about a controller that has stopped to send reports.
    fn handle_silence(&mut self, device: &dyn HidDevice, now: Duration) {
        let last_input = *self.last_input.get_or_insert(now);
        if self.is_bluetooth {
            if self.mode != Some(REPORT_SIMPLE) && now >= last_input + BLUETOOTH_SILENCE {
                self.is_connected = false;
            }
        } else if !self.is_grip && now >= last_input + USB_SILENCE {
            // Steam may have told it to.
            self.last_input = Some(now);
            if let Err(err) = self.send_usb_once(device, USB_FORCE) {
                log::debug!("could not wake a Switch controller: {err}");
            }
        }
    }
}

/// The axes in the order of all reports.
const STICKS: [usize; 4] = [
    Axis::LeftX as usize,
    Axis::LeftY as usize,
    Axis::RightX as usize,
    Axis::RightY as usize,
];

fn send_triggers(joystick: &mut Joystick, is_left_down: bool, is_right_down: bool) {
    send_trigger(joystick, Axis::LeftTrigger, is_left_down);
    send_trigger(joystick, Axis::RightTrigger, is_right_down);
}

fn send_trigger(joystick: &mut Joystick, axis: Axis, is_down: bool) {
    let value = if is_down { i16::MAX } else { i16::MIN };
    joystick.send_axis(axis as usize, value);
}

/// Combines the directions whose bits are set.
fn hat_from_bits(data: u8, bits: &[(u8, u8)]) -> u8 {
    let directions = bits.iter().filter(|(mask, _)| data & mask != 0);
    directions.fold(hat::CENTERED, |hat, (_, direction)| hat | direction)
}

fn axis_from_hat(hat: u8, negative: u8, positive: u8) -> i16 {
    match hat {
        hat if hat & negative != 0 => i16::MIN,
        hat if hat & positive != 0 => i16::MAX,
        _ => 0,
    }
}

/// Turns the axes of a sensor to those of other controllers. `SendSensorUpdate`.
fn turned(model: Model, is_paired: bool, [x, y, z]: [f32; 3]) -> [f32; 3] {
    match model {
        Model::JoyConRight if is_paired => [y, -z, -x],
        _ if is_paired => [-y, z, -x],
        // Joy-Cons are held sideways.
        Model::JoyConLeft => [-x, z, y],
        Model::JoyConRight => [x, -z, y],
        _ => [-y, z, -x],
    }
}

/// `EncodeRumbleHighAmplitude`. The one for low amplitudes has the same steps.
fn amplitude_step(amplitude: u16) -> u8 {
    /// From <https://github.com/dekuNukem/Nintendo_Switch_Reverse_Engineering>.
    #[rustfmt::skip]
    const STEPS: [u16; 101] = [
        0, 514, 775, 921, 1096, 1303, 1550, 1843, 2192, 2606, 3100, 3686, 4383, 5213, 6199, 7372,
        7698, 8039, 8395, 8767, 9155, 9560, 9984, 10426, 10887, 11369, 11873, 12398, 12947, 13520,
        14119, 14744, 15067, 15397, 15734, 16079, 16431, 16790, 17158, 17534, 17918, 18310, 18711,
        19121, 19540, 19967, 20405, 20851, 21308, 21775, 22251, 22739, 23236, 23745, 24265, 24797,
        25340, 25894, 26462, 27041, 27633, 28238, 28856, 29488, 30134, 30794, 31468, 32157, 32861,
        33581, 34316, 35068, 35836, 36620, 37422, 38242, 39079, 39935, 40809, 41703, 42616, 43549,
        44503, 45477, 46473, 47491, 48531, 49593, 50679, 51789, 52923, 54082, 55266, 56476, 57713,
        58977, 60268, 61588, 62936, 64315, 65535,
    ];
    STEPS.partition_point(|&step| step < amplitude) as u8
}

/// `EncodeRumble`, with SDL's frequencies.
fn encode_rumble(low: u16, high: u16) -> [u8; 4] {
    const HIGH_FREQUENCY: u8 = 0x74;
    const LOW_FREQUENCY: u8 = 0x3d;
    let low = amplitude_step(low);
    [
        HIGH_FREQUENCY,
        amplitude_step(high) * 2,
        LOW_FREQUENCY | (low & 1) << 7,
        0x40 + low / 2,
    ]
}

impl Driver for Switch {
    fn joystick(&self) -> Joystick {
        let mut joystick = Joystick::new_gamepad(BUTTON_COUNT);
        for &(kind, _) in self.sensors() {
            joystick.add_sensor(kind, 200.0);
        }
        joystick
    }

    fn is_connected(&self) -> bool {
        self.is_connected
    }

    /// `HIDAPI_DriverSwitch_OpenJoystick`.
    fn open(&mut self, device: &dyn HidDevice, player: usize) {
        self.last_input = None;
        if self.is_input_only {
            return;
        }
        self.has_sensors_on = false;
        self.has_sensor_data = false;
        self.rumble = [self.neutral_rumble; 2];
        // One report can tell which kind it sends.
        let mut data = [0; PACKET_LENGTH];
        if self.initial_mode.is_none()
            && let Ok(1..) = device.read(&mut data, Duration::ZERO)
        {
            self.guess_initial_mode(data[0]);
        }
        self.mode = self.initial_mode;

        self.load_sticks(device);
        if self.has_sensors {
            self.imu_scale = self.load_imu(device).unwrap_or_default();
        }
        let mut result = self.send(device, COMMAND_ENABLE_VIBRATION, &[1]).map(drop);
        result = result.and(self.update_mode(device));
        if !self.is_bluetooth {
            result = result.and(self.send_usb_once(device, USB_FORCE));
        }
        if let Err(err) = result {
            log::debug!("could not set up all of a Switch controller: {err}");
        }
        self.set_player(device, player);
    }

    fn set_player(&mut self, device: &dyn HidDevice, player: usize) {
        if self.is_input_only {
            return;
        }
        let lights = PLAYER_LIGHTS[player % PLAYER_LIGHTS.len()];
        if let Err(err) = self.send(device, COMMAND_PLAYER_LIGHTS, &[lights]) {
            log::debug!("could not set the lights of a Switch controller: {err}");
        }
    }

    fn set_paired(&mut self, is_paired: bool) {
        self.is_paired = is_paired;
        self.battery = None;
    }

    fn battery(&self) -> Option<Battery> {
        self.battery
    }

    /// Goes back to the simple reports, which other programs expect.
    fn close(&mut self, device: &dyn HidDevice) {
        if !self.is_input_only
            && matches!(self.initial_mode, None | Some(REPORT_SIMPLE))
            && let Err(err) = self.set_mode(device, REPORT_SIMPLE)
        {
            log::debug!("could not leave a Switch controller as it was: {err}");
        }
    }

    fn update(
        &mut self,
        device: &dyn HidDevice,
        joystick: &mut Joystick,
        now: Duration,
    ) -> io::Result<()> {
        let mut has_report = false;
        loop {
            let mut data = [0; PACKET_LENGTH];
            let size = device.read(&mut data, Duration::ZERO)?;
            if size == 0 {
                break;
            }
            has_report = true;
            self.last_input = Some(now);
            if !self.is_connected {
                self.is_connected = true;
                return Ok(());
            }
            if self.is_input_only {
                if size >= 7 {
                    self.handle_input_only(joystick, &data);
                }
                continue;
            }
            self.guess_initial_mode(data[0]);
            match data[0] {
                REPORT_SIMPLE if size >= 12 => {
                    self.mode = Some(REPORT_SIMPLE);
                    self.handle_simple(joystick, &data[1..]);
                }
                REPORT_FULL | REPORT_FULL_AND_MCU if size >= OUTPUT_LENGTH => {
                    self.mode = Some(data[0]);
                    self.is_enhanced = true;
                    self.handle_full(device, joystick, &data[1..], now);
                }
                _ => {}
            }
        }
        if !has_report && !self.is_input_only && self.is_connected {
            self.handle_silence(device, now);
        }
        Ok(())
    }

    fn set_sensors_enabled(&mut self, device: &dyn HidDevice, is_enabled: bool) -> io::Result<()> {
        self.is_enhanced = true;
        self.has_sensors_on = is_enabled;
        self.samples = (0, None);
        self.update_mode(device)?;
        self.send(device, COMMAND_ENABLE_IMU, &[is_enabled.into()])?;
        Ok(())
    }

    /// The light around Home.
    fn can_set_light(&self) -> bool {
        self.has_home_light && matches!(self.model, Model::Pro | Model::JoyConRight)
    }

    /// `SetHomeLED`.
    fn set_light(&mut self, device: &dyn HidDevice, color: [u8; 3]) -> io::Result<()> {
        let brightest = color.into_iter().max().unwrap_or(0);
        let percent = (f32::from(brightest) / 255.0 * 100.0) as u8;
        let intensity = match percent {
            0 => 0,
            1..65 => (percent + 5) / 10,
            _ => (15.0 * (f32::from(percent) / 100.0).powf(2.13)).ceil() as u8,
        } << 4;
        // One cycle that doesn't repeat, and stays as it is at its end.
        let report = self.command_report(COMMAND_HOME_LIGHT, &[0x01, intensity, intensity, 0]);
        // Nobody has to wait for the answer.
        device.write(&report)
    }

    /// The data is a rumble report, or a command and what goes with it.
    fn send_effect(&mut self, device: &dyn HidDevice, data: &[u8]) -> io::Result<()> {
        const RUMBLE_LENGTH: usize = 10;
        match data {
            _ if self.is_input_only => Err(io::ErrorKind::Unsupported.into()),
            &[OUTPUT_RUMBLE, _, a, b, c, d, e, f, g, h] => {
                self.rumble = [[a, b, c, d], [e, f, g, h]];
                let report = self.rumble_report();
                device.write(&report)
            }
            _ if data.len() == RUMBLE_LENGTH => Err(io::ErrorKind::Unsupported.into()),
            // It would send nothing any more.
            [COMMAND_INPUT_MODE, _, ..] if !self.is_bluetooth => Ok(()),
            [COMMAND_HOME_LIGHT, _, ..] if !self.has_home_light => Ok(()),
            [command, payload @ ..] if (1..=255).contains(&payload.len()) => {
                self.send(device, *command, payload).map(drop)
            }
            _ => Err(io::ErrorKind::Unsupported.into()),
        }
    }

    fn can_rumble(&self) -> bool {
        self.model == Model::Pro || self.model.is_joycon()
    }

    fn rumble(&mut self, low: u16, high: u16) -> Option<Vec<u8>> {
        if self.is_input_only {
            return None;
        }
        let rumble = if low == 0 && high == 0 {
            self.neutral_rumble
        } else {
            encode_rumble(low, high)
        };
        self.rumble = [rumble; 2];
        Some(self.rumble_report())
    }

    fn rumble_resend(&self) -> Duration {
        RUMBLE_RESEND
    }

    fn rumble_interval(&self) -> Duration {
        RUMBLE_INTERVAL
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::hid::fake::FakeDevice;

    fn info(product_id: u16, bus: Bus) -> HidInfo {
        HidInfo {
            vendor_id: VENDOR_NINTENDO,
            product_id,
            bus,
            ..Default::default()
        }
    }

    /// Answers as a real controller of this model does.
    pub(crate) fn answers(model: u8) -> impl Fn(&[u8]) -> Vec<Vec<u8>> + Send {
        move |report| {
            let mut reply = vec![0; 49];
            match report[0] {
                OUTPUT_USB if report[1] == USB_FORCE => return Vec::new(),
                OUTPUT_USB => {
                    reply[..2].copy_from_slice(&[REPORT_USB_REPLY, report[1]]);
                    reply[3..10].copy_from_slice(&[model, 6, 5, 4, 3, 2, 1]);
                }
                OUTPUT_COMMAND => {
                    let data = &report[11..];
                    reply[0] = REPORT_REPLY;
                    reply[13..15].copy_from_slice(&[0x90, report[10]]);
                    match report[10] {
                        COMMAND_DEVICE_INFO => {
                            reply[17] = model;
                            reply[19..25].copy_from_slice(&[1, 2, 3, 4, 5, 6]);
                        }
                        COMMAND_READ_FLASH => {
                            reply[15..20].copy_from_slice(&data[..5]);
                            let address = u32::from_le_bytes([data[0], data[1], data[2], data[3]]);
                            let data: Vec<u8> = match address {
                                // 2000 in the center, 1000 to each side.
                                0x603d => [
                                    [0xe8, 0x83, 0x3e],
                                    [0xd0, 0x07, 0x7d],
                                    [0xe8, 0x83, 0x3e],
                                    [0xd0, 0x07, 0x7d],
                                    [0xe8, 0x83, 0x3e],
                                    [0xe8, 0x83, 0x3e],
                                ]
                                .concat(),
                                0x6020 => [0i16, 0, 0, 16384, 16384, 16384, 10, 0, 0]
                                    .into_iter()
                                    .chain([13381, 13371, 13371])
                                    .flat_map(i16::to_le_bytes)
                                    .collect(),
                                _ => vec![0xff; 22],
                            };
                            reply[20..20 + data.len()].copy_from_slice(&data);
                        }
                        _ => {}
                    }
                }
                _ => return Vec::new(),
            }
            vec![reply]
        }
    }

    fn connected(model: u8, info: &HidInfo) -> (FakeDevice, Start) {
        let device = FakeDevice::default();
        device.answer(answers(model));
        let mut start = start(info, &device).unwrap();
        start.driver.open(&device, 0);
        (device, start)
    }

    pub(crate) fn full(changes: &[(usize, u8)]) -> Vec<u8> {
        let mut report = vec![0; 49];
        report[0] = REPORT_FULL;
        // Both sticks in the center.
        report[6..12].copy_from_slice(&[0xd0, 0x07, 0x7d, 0xd0, 0x07, 0x7d]);
        for &(at, value) in changes {
            report[at] = value;
        }
        report
    }

    fn update(driver: &mut dyn Driver, device: &FakeDevice, joystick: &mut Joystick, ms: u64) {
        driver
            .update(device, joystick, Duration::from_millis(ms))
            .unwrap();
    }

    fn pressed(joystick: &Joystick) -> Vec<usize> {
        let buttons = joystick.buttons().iter().enumerate();
        buttons
            .filter_map(|(number, &is_down)| is_down.then_some(number))
            .collect()
    }

    fn commands(device: &FakeDevice) -> Vec<(u8, u8)> {
        let written = std::mem::take(&mut *device.written.lock().unwrap());
        let commands = written.iter().filter(|report| report[0] == OUTPUT_COMMAND);
        commands.map(|report| (report[10], report[11])).collect()
    }

    #[test]
    fn models() {
        assert!(is_supported(&info(SWITCH_PRO, Bus::Usb)));
        assert!(is_supported(&info(SWITCH_JOYCON_GRIP, Bus::Usb)));
        // The Pro Controller of the Switch 2.
        assert!(!is_supported(&info(0x2069, Bus::Usb)));
        let hori = |product_id, product: &str| HidInfo {
            vendor_id: 0x0f0d,
            product_id,
            product: product.to_owned(),
            ..Default::default()
        };
        assert!(is_supported(&hori(0x00c1, "HORIPAD")));
        assert!(!is_supported(&hori(0x00dc, "HORIPAD S")));
        assert!(!is_supported(&hori(0x00f6, "HORI Wireless Switch Pad")));
        assert!(is_supported(&hori(0x00f6, "Lic Pro Controller")));
    }

    #[test]
    fn every_button_of_a_pro_controller() {
        let (device, start) = connected(3, &info(SWITCH_PRO, Bus::Usb));
        assert_eq!(start.serial.as_deref(), Some("01-02-03-04-05-06"));
        assert_eq!(start.kind, Some(GamepadKind::SwitchPro));
        let mut driver = start.driver;
        let mut joystick = driver.joystick();
        // B, A, Y, X, minus, Home, plus, the sticks, L, R and the camera.
        let bits = [
            (3, 0x04),
            (3, 0x08),
            (3, 0x01),
            (3, 0x02),
            (4, 0x01),
            (4, 0x10),
            (4, 0x02),
            (4, 0x08),
            (4, 0x04),
            (5, 0x40),
            (3, 0x40),
            (4, 0x20),
        ];
        for (button, bit) in bits.into_iter().enumerate() {
            device.push(&full(&[bit]));
            update(&mut *driver, &device, &mut joystick, 0);
            assert_eq!(pressed(&joystick), [button]);
        }
        device.push(&full(&[(5, 0x86), (2, 0x90), (6, 0xb8), (7, 0x0b)]));
        update(&mut *driver, &device, &mut joystick, 0);
        assert_eq!(joystick.hats(), [hat::UP | hat::RIGHT]);
        let axes: Vec<_> = joystick.axes().collect();
        // The left stick is as far to the right as it was calibrated for.
        assert_eq!(axes[0], 32767);
        assert_eq!(axes[4..], [32767, -32768]);
        let battery = joystick.battery().unwrap();
        assert_eq!(battery.percent, 100);
        assert_eq!(battery.state, PowerState::Charged);
    }

    #[test]
    fn calibration_of_the_sticks() {
        assert_eq!(pair(&[0xe8, 0x83, 0x3e]), [1000, 1000]);
        let mut range = Range::new(2000, 1000, 1000);
        assert_eq!(range.apply(2000), 0);
        assert_eq!(range.apply(2350), 16383);
        assert_eq!(range.apply(1300), -32768);
        // It gets larger with the stick.
        assert_eq!(range.apply(3000), 32767);
        assert_eq!(range.apply(2700), 22936);
        assert_eq!(Range::new(0xfff, 0xfff, 0xfff).center, 2048);
    }

    #[test]
    fn joycons_are_held_sideways() {
        let (device, start) = connected(1, &info(SWITCH_JOYCON_LEFT, Bus::Bluetooth));
        assert_eq!(start.kind, Some(GamepadKind::JoyConLeft));
        assert_eq!(start.guid_type, 1);
        assert!(commands(&device).contains(&(COMMAND_INPUT_MODE, REPORT_FULL)));
        let mut driver = start.driver;
        let mut joystick = driver.joystick();
        // The directional pad's left button is at the bottom now, and the
        // stick to its right is up.
        device.push(&full(&[(5, 0x08), (6, 0xb8), (7, 0x0b)]));
        update(&mut *driver, &device, &mut joystick, 0);
        assert_eq!(pressed(&joystick), [Button::South as usize]);
        let axes: Vec<_> = joystick.axes().collect();
        assert_eq!(axes[1], -32768);

        let (device, start) = connected(2, &info(SWITCH_JOYCON_RIGHT, Bus::Bluetooth));
        let mut driver = start.driver;
        let mut joystick = driver.joystick();
        // A, and the simple reports until the full ones come.
        device.push(&full(&[(3, 0x08)]));
        update(&mut *driver, &device, &mut joystick, 0);
        assert_eq!(pressed(&joystick), [Button::South as usize]);
        device.push(&[0x3f, 0x02, 0, 3, 0, 0x80, 0, 0x80, 0, 0x80, 0, 0x80]);
        update(&mut *driver, &device, &mut joystick, 0);
        assert_eq!(pressed(&joystick), [Button::East as usize]);
        assert_eq!(joystick.axes().next(), Some(32767));
        // The left one with the simple reports has no hat.
        assert_eq!(joystick.hats(), [hat::CENTERED]);
    }

    #[test]
    fn simple_reports_until_sensors_are_wanted() {
        let device = FakeDevice::default();
        device.answer(answers(3));
        let simple = [0x3f, 0x01, 0x80, 2, 0, 0x80, 0, 0, 0, 0x80, 0xff, 0xff];
        device.push(&simple);
        let mut driver = start(&info(SWITCH_PRO, Bus::Bluetooth), &device)
            .unwrap()
            .driver;
        driver.open(&device, 1);
        let sent = commands(&device);
        assert!(
            sent.iter()
                .all(|(command, _)| *command != COMMAND_INPUT_MODE)
        );
        assert!(sent.contains(&(COMMAND_PLAYER_LIGHTS, 3)));

        let mut joystick = driver.joystick();
        device.push(&simple);
        update(&mut *driver, &device, &mut joystick, 0);
        assert_eq!(pressed(&joystick), [Button::South as usize]);
        assert_eq!(joystick.hats(), [hat::RIGHT]);
        let axes: Vec<_> = joystick.axes().collect();
        assert_eq!(axes, [0, -32768, 0, 32767, -32768, 32767]);

        joystick.enable_sensor(Sensor::Gyroscope, true);
        joystick.enable_sensor(Sensor::Accelerometer, true);
        driver.set_sensors_enabled(&device, true).unwrap();
        let expected = [(COMMAND_INPUT_MODE, REPORT_FULL), (COMMAND_ENABLE_IMU, 1)];
        assert_eq!(commands(&device), expected);
        let mut report = full(&[]);
        // 1 g upwards, and 936/13371 degrees per second for each step.
        for sample in 0..3 {
            let at = 13 + sample * 12;
            report[at + 4..at + 6].copy_from_slice(&4096i16.to_le_bytes());
            report[at + 6..at + 8].copy_from_slice(&1010i16.to_le_bytes());
        }
        device.push(&report);
        update(&mut *driver, &device, &mut joystick, 0);
        let data = joystick.sensor_data(Sensor::Accelerometer).unwrap();
        assert!((data[1] - GRAVITY).abs() < 1e-3, "{data:?}");
        let data = joystick.sensor_data(Sensor::Gyroscope).unwrap();
        let expected = -(70.0027f32.to_radians());
        assert!((data[2] - expected).abs() < 1e-3, "{data:?}");

        // It is left as it was.
        commands(&device);
        driver.close(&device);
        let expected = [(COMMAND_INPUT_MODE, REPORT_SIMPLE)];
        assert_eq!(commands(&device), expected);
    }

    #[test]
    fn rumble_has_steps() {
        // SDL's table from 0 to 0xc8, and from 0x0040 to 0x0072.
        assert_eq!(encode_rumble(65535, 65535), [0x74, 0xc8, 0x3d, 0x72]);
        assert_eq!(encode_rumble(514, 515), [0x74, 0x04, 0xbd, 0x40]);
        assert_eq!(encode_rumble(0, 1), [0x74, 0x02, 0x3d, 0x40]);
        let (_, start) = connected(3, &info(SWITCH_PRO, Bus::Bluetooth));
        let mut driver = start.driver;
        assert!(driver.can_rumble());
        let first = driver.rumble(0, 65535).unwrap();
        assert_eq!(first.len(), 49);
        assert_eq!(first[0], 0x10);
        assert_eq!(first[2..10], [0x74, 0xc8, 0x3d, 0x40].repeat(2));
        let second = driver.rumble(0, 0).unwrap();
        assert_eq!(second[1], (first[1] + 1) & 0x0f);
        assert_eq!(second[2..10], [0, 1, 0x40, 0x40].repeat(2));
    }

    #[test]
    fn silence() {
        let pro = info(SWITCH_PRO, Bus::Usb);
        let (device, start) = connected(3, &pro);
        let mut driver = start.driver;
        let mut joystick = driver.joystick();
        device.written.lock().unwrap().clear();
        for (time, count) in [(0, 0), (99, 0), (100, 1), (150, 1), (200, 2)] {
            update(&mut *driver, &device, &mut joystick, time);
            assert_eq!(device.written.lock().unwrap().len(), count);
        }
        assert!(driver.is_connected());

        let (device, start) = connected(1, &info(SWITCH_JOYCON_LEFT, Bus::Bluetooth));
        let mut driver = start.driver;
        update(&mut *driver, &device, &mut joystick, 0);
        update(&mut *driver, &device, &mut joystick, 2999);
        assert!(driver.is_connected());
        update(&mut *driver, &device, &mut joystick, 3000);
        assert!(!driver.is_connected());
        device.push(&full(&[]));
        update(&mut *driver, &device, &mut joystick, 5000);
        assert!(driver.is_connected());
    }

    #[test]
    fn some_do_not_answer() {
        let device = FakeDevice::default();
        // With a cable, that means that it only charges.
        assert!(start(&info(SWITCH_PRO, Bus::Usb), &device).is_none());
        let mut start = start(&info(SWITCH_PRO, Bus::Bluetooth), &device).unwrap();
        assert_eq!(start.name, Some("Nintendo Switch Pro Controller"));
        assert_eq!((start.ids, start.serial), (None, None));
        start.driver.open(&device, 0);
        start.driver.close(&device);
    }

    #[test]
    fn input_only_controllers() {
        let mut fight_pad = info(0x0185, Bus::Usb);
        fight_pad.vendor_id = VENDOR_PDP;
        let device = FakeDevice::default();
        let start = start(&fight_pad, &device).unwrap();
        assert_eq!(start.kind, Some(GamepadKind::GameCube));
        let mut driver = start.driver;
        assert!(!driver.can_rumble());
        assert_eq!(driver.rumble(1, 1), None);
        let mut joystick = driver.joystick();
        device.push(&[0x42, 0x20, 4, 0, 255, 128, 128]);
        update(&mut *driver, &device, &mut joystick, 0);
        assert_eq!(pressed(&joystick), [Button::East as usize, SHARE]);
        assert_eq!(joystick.hats(), [hat::DOWN]);
        let axes: Vec<_> = joystick.axes().collect();
        assert_eq!(axes, [-32768, 32767, 0, 0, 32767, -32768]);
        assert!(device.written.lock().unwrap().is_empty());
    }

    #[test]
    fn strange_reports_do_no_harm() {
        for model in 0..=20 {
            let (device, start) = connected(model, &info(SWITCH_PRO, Bus::Bluetooth));
            let mut driver = start.driver;
            let mut joystick = driver.joystick();
            driver.set_sensors_enabled(&device, true).unwrap();
            for id in [0x21, 0x30, 0x31, 0x3f, 0x81, 0xff] {
                for len in 1..=64 {
                    for byte in [0, 0xff] {
                        let mut report = vec![byte; len];
                        report[0] = id;
                        device.push(&report);
                    }
                }
            }
            update(&mut *driver, &device, &mut joystick, 0);
        }
    }

    #[test]
    fn light_around_home() {
        for (model, product_id, has_light) in [
            (3, SWITCH_PRO, true),
            (2, SWITCH_JOYCON_RIGHT, true),
            (1, SWITCH_JOYCON_LEFT, false),
            (6, SWITCH_PRO, false),
            (11, SWITCH_PRO, false),
        ] {
            let (_, start) = connected(model, &info(product_id, Bus::Bluetooth));
            assert_eq!(start.driver.can_set_light(), has_light, "{model}");
        }
        let (device, start) = connected(3, &info(SWITCH_PRO, Bus::Bluetooth));
        let mut driver = start.driver;
        for (color, intensity) in [([0, 0, 0], 0x00), ([0, 128, 5], 0x50), ([255, 0, 0], 0xf0)] {
            commands(&device);
            driver.set_light(&device, color).unwrap();
            let written = device.written.lock().unwrap().pop().unwrap();
            assert_eq!(written[10..15], [0x38, 1, intensity, intensity, 0]);
        }
    }

    #[test]
    fn raw_effects() {
        let (device, start) = connected(6, &info(SWITCH_PRO, Bus::Usb));
        let mut driver = start.driver;
        commands(&device);
        let effect = [OUTPUT_RUMBLE, 0, 1, 2, 3, 4, 5, 6, 7, 8];
        driver.send_effect(&device, &effect).unwrap();
        let written = device.written.lock().unwrap().pop().unwrap();
        assert_eq!((written[0], &written[2..10]), (OUTPUT_RUMBLE, &effect[2..]));
        // Both of these would do harm here, so they do nothing.
        driver.send_effect(&device, &[0x03, 0x3f]).unwrap();
        driver.send_effect(&device, &[0x38, 1, 0, 0, 0]).unwrap();
        assert_eq!(commands(&device), []);
        driver.send_effect(&device, &[0x30, 0x0f]).unwrap();
        assert_eq!(commands(&device), [(0x30, 0x0f)]);
        for effect in [&[][..], &[0x30], &[9; 10], &[0x30; 257]] {
            assert!(driver.send_effect(&device, effect).is_err());
        }
    }
}
