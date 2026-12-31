//! The Steam Controller of 2015, translated from SDL's `SDL_hidapi_steam.c`.
//!
//! It comes with a cable, over Bluetooth or through a dongle, which has one HID
//! device for each controller that it can have. The right touchpad is the right
//! stick. As in SDL there is no rumble.

use std::f32::consts::PI;
use std::io;
use std::thread;
use std::time::Duration;

use super::{Driver, Start};
use crate::hid::{Bus, HidDevice, HidInfo};
use crate::ids::*;
use crate::joystick::{Joystick, hat};
use crate::types::{Axis, Button, Sensor};

/// The length of all feature reports, with the 0 that they start with.
const FEATURE_LENGTH: usize = 65;
const CLEAR_DIGITAL_MAPPINGS: u8 = 0x81;
const GET_ATTRIBUTES: u8 = 0x83;
const SET_DEFAULT_DIGITAL_MAPPINGS: u8 = 0x85;
const SET_SETTINGS: u8 = 0x87;
const LOAD_DEFAULT_SETTINGS: u8 = 0x8e;
const DONGLE_COMMIT_DEVICE: u8 = 0xb3;
const DONGLE_GET_WIRELESS_STATE: u8 = 0xb4;

const ATTRIBUTE_INTERVAL: u8 = 11;

const SETTING_LEFT_TOUCHPAD: u8 = 7;
const SETTING_RIGHT_TOUCHPAD: u8 = 8;
const SETTING_SMOOTH_MOUSE: u8 = 24;
const SETTING_IMU_MODE: u8 = 48;
const SETTING_WIRELESS_VERSION: u8 = 49;
const TOUCHPAD_MOUSE: u16 = 0;
const TOUCHPAD_NONE: u16 = 7;
const IMU_OFF: u16 = 0;
/// Accelerometer and gyroscope.
const IMU_RAW: u16 = 0x0008 | 0x0010;

const PACKET_STATE: u8 = 1;
const PACKET_WIRELESS: u8 = 3;
const PACKET_STATE_BLE: u8 = 7;

/// Over Bluetooth, everything is cut into segments with this id, a header and
/// up to 18 bytes.
const BLE_REPORT: u8 = 3;
const SEGMENT_DATA: usize = 18;
const SEGMENT_LENGTH: usize = SEGMENT_DATA + 2;
const SEGMENT_HAS_DATA: u8 = 0x80;
const SEGMENT_IS_LAST: u8 = 0x40;
const SEGMENT_NUMBER: u8 = 0x07;

/// The controller answers with an error while its radio is busy.
const ATTEMPTS: usize = 50;
const ATTEMPT_INTERVAL: Duration = Duration::from_micros(500);

/// The longest reports that are read.
const REPORT_LENGTH: usize = 128;
const DEFAULT_INTERVAL_US: u32 = 9000;
const GRAVITY: f32 = 9.80665;
/// The touchpads are built in at this angle.
const TOUCHPAD_ANGLE: f32 = 15.0 / 180.0 * PI;
const TRIGGER_MAX: i32 = 26000;

/// The bits of the joystick's buttons, in their order. The last two are the
/// right and the left grip.
const BUTTONS: [u32; 13] = {
    let mut buttons = [0; 13];
    buttons[Button::South as usize] = 0x0000_0080;
    buttons[Button::East as usize] = 0x0000_0020;
    buttons[Button::West as usize] = 0x0000_0040;
    buttons[Button::North as usize] = 0x0000_0010;
    buttons[Button::Back as usize] = 0x0000_1000;
    buttons[Button::Guide as usize] = 0x0000_2000;
    buttons[Button::Start as usize] = 0x0000_4000;
    buttons[Button::LeftStick as usize] = STICK_CLICK;
    buttons[Button::RightStick as usize] = 0x0004_0000;
    buttons[Button::LeftShoulder as usize] = 0x0000_0008;
    buttons[Button::RightShoulder as usize] = 0x0000_0004;
    buttons[11] = 0x0001_0000;
    buttons[12] = 0x0000_8000;
    buttons
};
const LEFT_TOUCHPAD_CLICK: u32 = 0x0002_0000;
const LEFT_TOUCHPAD_TOUCH: u32 = 0x0008_0000;
const RIGHT_TOUCHPAD_TOUCH: u32 = 0x0010_0000;
const STICK_CLICK: u32 = 0x0040_0000;
/// Reports have the left touchpad and the stick in turns.
const TOUCHPAD_AND_STICK: u32 = 0x0080_0000;

const HATS: [(u32, u8); 4] = [
    (0x0100, hat::UP),
    (0x0200, hat::RIGHT),
    (0x0400, hat::LEFT),
    (0x0800, hat::DOWN),
];

pub(super) fn is_supported(info: &HidInfo) -> bool {
    info.vendor_id == VENDOR_VALVE
        && STEAM_CONTROLLERS.contains(&info.product_id)
        && (info.bus == Bus::Bluetooth
            || match info.product_id {
                STEAM_CONTROLLER_DONGLE => matches!(info.interface, Some(1..=4)),
                // The others are a mouse and a keyboard.
                _ => info.interface == Some(2),
            })
}

/// Puts the segments of Bluetooth reports together.
#[derive(Default)]
struct Assembler {
    data: Vec<u8>,
}

impl Assembler {
    /// Returns the whole packet with its last segment.
    fn push(&mut self, segment: &[u8]) -> Option<Vec<u8>> {
        // It can be a mouse or keyboard until it is told not to be.
        if segment.first() != Some(&BLE_REPORT) {
            return None;
        }
        if segment.len() != SEGMENT_LENGTH {
            self.data.clear();
            return None;
        }
        let header = segment[1];
        if header & SEGMENT_HAS_DATA == 0 {
            return None;
        }
        let start = usize::from(header & SEGMENT_NUMBER) * SEGMENT_DATA;
        if start != self.data.len() {
            self.data.clear();
            if start != 0 {
                return None;
            }
        }
        self.data.extend(&segment[2..]);
        (header & SEGMENT_IS_LAST != 0).then(|| std::mem::take(&mut self.data))
    }
}

#[derive(Default)]
struct State {
    /// The number of the last packet, which can come more than once.
    packet: Option<u32>,
    buttons: u32,
    triggers: [u8; 2],
    stick: [i16; 2],
    /// The right touchpad, turned upright.
    touchpad: [i16; 2],
    acceleration: [i16; 3],
    gyroscope: [i16; 3],
}

fn values<const N: usize>(data: &[u8]) -> [i16; N] {
    std::array::from_fn(|index| i16::from_le_bytes([data[index * 2], data[index * 2 + 1]]))
}

/// The right touchpad's position as that of a stick.
fn turned([x, y]: [i16; 2], is_touched: bool) -> [i16; 2] {
    let (sin, cos) = TOUCHPAD_ANGLE.sin_cos();
    let (x, y) = (f32::from(x), f32::from(y));
    // This is SDL's, to be sure that a touch is noticed.
    let offset = if is_touched { 1000 } else { 0 };
    [cos * x - sin * y, sin * x + cos * y].map(|value| {
        let value = value as i32 + offset;
        value.clamp(i16::MIN.into(), i16::MAX.into()) as i16
    })
}

impl State {
    /// `UpdateSteamControllerState`. Returns whether this was new.
    fn read(&mut self, data: &[u8]) -> bool {
        match data {
            [1, 0, PACKET_STATE, ..] if data.len() >= 40 => {
                if !self.read_common(data) {
                    return false;
                }
                self.acceleration = values(&data[28..]);
                self.gyroscope = values(&data[34..]);
                true
            }
            [1, 0, PACKET_STATE_BLE, ..] if data.len() >= 33 => {
                if !self.read_common(data) {
                    return false;
                }
                // Only one of them is there. SDL sets the other to 0.
                match data[24] {
                    2 => self.acceleration = values(&data[25..]),
                    3 => self.gyroscope = values(&data[25..]),
                    _ => {}
                }
                true
            }
            [first, _, ..] if first & 0x0f == 4 => self.read_chunks(data).is_some(),
            _ => false,
        }
    }

    /// `FormatStatePacketUntilGyro`.
    fn read_common(&mut self, data: &[u8]) -> bool {
        let packet = u32::from_le_bytes([data[4], data[5], data[6], data[7]]);
        if self.packet.replace(packet) == Some(packet) {
            return false;
        }
        let mut buttons = u32::from_le_bytes([data[8], data[9], data[10], 0]);
        self.triggers = [data[11], data[12]];
        let has_both = buttons & TOUCHPAD_AND_STICK != 0;
        if buttons & LEFT_TOUCHPAD_TOUCH == 0 {
            self.stick = values(&data[16..]);
            // Old controllers have only one bit for both clicks.
            if !has_both && buttons & LEFT_TOUCHPAD_CLICK != 0 {
                buttons ^= LEFT_TOUCHPAD_CLICK;
                buttons |= STICK_CLICK;
            }
        } else if !has_both {
            self.stick = [0; 2];
        }
        self.buttons = buttons;
        let is_touched = buttons & RIGHT_TOUCHPAD_TOUCH != 0;
        self.touchpad = turned(values(&data[20..]), is_touched);
        true
    }

    /// `UpdateBLESteamControllerState`. The packets have only what has changed.
    /// `None` if there is less than it says.
    fn read_chunks(&mut self, data: &[u8]) -> Option<()> {
        let (header, mut rest) = data.split_at_checked(2)?;
        let mut take = |len| {
            let (chunk, others) = rest.split_at_checked(len)?;
            rest = others;
            Some(chunk)
        };
        let has = |byte: usize, mask: u8| header[byte] & mask != 0;
        if has(0, 0x10) {
            let bits = take(3)?;
            self.buttons = u32::from_le_bytes([bits[0], bits[1], bits[2], 0]);
        }
        if has(0, 0x20) {
            let triggers = take(2)?;
            self.triggers = [triggers[0], triggers[1]];
        }
        if has(0, 0x40) {
            // Buttons that this controller doesn't have.
            take(3)?;
        }
        if has(0, 0x80) {
            self.stick = values(take(4)?);
        }
        if has(1, 0x01) {
            // The left touchpad.
            take(4)?;
        }
        if has(1, 0x02) {
            let is_touched = self.buttons & RIGHT_TOUCHPAD_TOUCH != 0;
            self.touchpad = turned(values(take(4)?), is_touched);
        }
        if has(1, 0x04) {
            self.acceleration = values(take(6)?);
        }
        if has(1, 0x08) {
            self.gyroscope = values(take(6)?);
        }
        Some(())
    }

    fn send(&self, joystick: &mut Joystick) {
        for (button, mask) in BUTTONS.into_iter().enumerate() {
            joystick.send_button(button, self.buttons & mask != 0);
        }
        let directions = HATS.iter().filter(|(mask, _)| self.buttons & mask != 0);
        joystick.send_hat(0, directions.fold(hat::CENTERED, |hat, (_, bit)| hat | bit));

        let [left, right] = self.triggers.map(|value| {
            let value = (i32::from(value) * 129).min(TRIGGER_MAX);
            (value * 32767 / TRIGGER_MAX * 2 - 32768) as i16
        });
        let ([left_x, left_y], [right_x, right_y]) = (self.stick, self.touchpad);
        for (axis, value) in [
            (Axis::LeftTrigger, left),
            (Axis::RightTrigger, right),
            (Axis::LeftX, left_x),
            (Axis::LeftY, !left_y),
            (Axis::RightX, right_x),
            (Axis::RightY, !right_y),
        ] {
            joystick.send_axis(axis as usize, value);
        }
    }
}

struct SteamController {
    is_bluetooth: bool,
    is_connected: bool,
    has_sensors_on: bool,
    /// The time between two reports in microseconds.
    interval: u32,
    sensor_time: Duration,
    assembler: Assembler,
    state: State,
}

pub(super) fn start(info: &HidInfo, device: &dyn HidDevice) -> Option<Start> {
    let mut driver = SteamController {
        is_bluetooth: info.bus == Bus::Bluetooth,
        is_connected: true,
        has_sensors_on: false,
        interval: DEFAULT_INTERVAL_US,
        sensor_time: Duration::ZERO,
        assembler: Assembler::default(),
        state: State::default(),
    };
    if info.product_id == STEAM_CONTROLLER_DONGLE {
        driver.is_connected = driver.ask_dongle(device);
    }
    Some(Start {
        driver: Box::new(driver),
        name: Some("Steam Controller"),
        // Windows has garbage there.
        serial: Some(String::new()),
        kind: None,
        ids: None,
        guid_type: 0,
        guid_version: None,
        mapping: None,
    })
}

/// Whether a dongle's controller has come or gone, if the packet tells it.
fn wireless_event(data: &[u8]) -> Option<bool> {
    const DISCONNECTED: u8 = 1;
    match data {
        [1, 0, PACKET_WIRELESS, len, event, ..] if *len >= 1 => Some(*event != DISCONNECTED),
        _ => None,
    }
}

fn attempt<T>(mut action: impl FnMut() -> io::Result<T>) -> io::Result<T> {
    for _ in 1..ATTEMPTS {
        if let Ok(result) = action() {
            return Ok(result);
        }
        thread::sleep(ATTEMPT_INTERVAL);
    }
    action()
}

impl SteamController {
    fn ask_dongle(&self, device: &dyn HidDevice) -> bool {
        if let Err(err) = self.send(device, &[DONGLE_GET_WIRELESS_STATE]) {
            log::debug!("could not ask a dongle for its Steam Controller: {err}");
            return false;
        }
        let mut data = [0; REPORT_LENGTH];
        for _ in 0..5 {
            match device.read(&mut data, Duration::from_millis(1)) {
                Ok(size) => {
                    if let Some(is_connected) = wireless_event(&data[..size]) {
                        return is_connected;
                    }
                }
                Err(_) => break,
            }
        }
        false
    }

    /// `SetFeatureReport`.
    fn send(&self, device: &dyn HidDevice, message: &[u8]) -> io::Result<()> {
        if !self.is_bluetooth {
            let mut data = [0; FEATURE_LENGTH];
            data[1..=message.len()].copy_from_slice(message);
            return attempt(|| device.send_feature_report(&data));
        }
        let count = message.chunks(SEGMENT_DATA).count();
        for (number, chunk) in message.chunks(SEGMENT_DATA).enumerate() {
            let mut data = [0; SEGMENT_LENGTH];
            data[0] = BLE_REPORT;
            data[1] = SEGMENT_HAS_DATA | number as u8;
            if number + 1 == count {
                data[1] |= SEGMENT_IS_LAST;
            }
            data[2..2 + chunk.len()].copy_from_slice(chunk);
            device.send_feature_report(&data)?;
        }
        Ok(())
    }

    fn set_settings(&self, device: &dyn HidDevice, settings: &[(u8, u16)]) -> io::Result<()> {
        let mut message = vec![SET_SETTINGS, settings.len() as u8 * 3];
        for (setting, value) in settings {
            message.push(*setting);
            message.extend(value.to_le_bytes());
        }
        self.send(device, &message)
    }

    /// `GetFeatureReport`, without the 0 at the start.
    fn receive(&self, device: &dyn HidDevice) -> Option<Vec<u8>> {
        const BLE_ATTEMPTS: usize = 8;
        if !self.is_bluetooth {
            let mut data = [0; FEATURE_LENGTH];
            let size = attempt(|| device.feature_report(&mut data)).ok()?;
            return Some(data[..size].get(1..)?.to_vec());
        }
        let mut assembler = Assembler::default();
        let mut failures = 0;
        // No packet has more than 8 segments.
        for _ in 0..BLE_ATTEMPTS * 8 {
            let mut data = [0; SEGMENT_LENGTH + 1];
            data[0] = BLE_REPORT;
            let size = device.feature_report(&mut data).unwrap_or(0);
            // On Windows the id is there twice.
            let start = usize::from(data[1] == BLE_REPORT);
            let segment = data[..size].get(start..).unwrap_or_default();
            let segment = &segment[..segment.len().min(SEGMENT_LENGTH)];
            if segment.len() > 1 && segment[1] & SEGMENT_HAS_DATA != 0 {
                failures = 0;
            } else {
                failures += 1;
                if failures == BLE_ATTEMPTS {
                    break;
                }
            }
            if let Some(packet) = assembler.push(segment)
                && packet.len() < FEATURE_LENGTH
            {
                return Some(packet);
            }
        }
        None
    }

    /// Reads the time between two reports.
    fn read_interval(&self, device: &dyn HidDevice) -> io::Result<u32> {
        self.send(device, &[GET_ATTRIBUTES])?;
        let mut answers = (0..10).filter_map(|_| self.receive(device));
        let answer = answers.find(|answer| answer.first() == Some(&GET_ATTRIBUTES));
        let answer = answer.ok_or(io::ErrorKind::TimedOut)?;
        let len = usize::from(*answer.get(1).unwrap_or(&0));
        let attributes = answer.get(2..2 + len).ok_or(io::ErrorKind::InvalidData)?;
        let interval = attributes.as_chunks::<5>().0.iter().find_map(|attribute| {
            let value = [attribute[1], attribute[2], attribute[3], attribute[4]];
            (attribute[0] == ATTRIBUTE_INTERVAL).then_some(u32::from_le_bytes(value))
        });
        Ok(interval
            .filter(|interval| *interval != 0)
            .unwrap_or(DEFAULT_INTERVAL_US))
    }

    /// `ResetSteamController`.
    fn reset(&mut self, device: &dyn HidDevice) -> io::Result<()> {
        self.interval = self.read_interval(device)?;
        self.send(device, &[CLEAR_DIGITAL_MAPPINGS])?;
        self.send(device, &[LOAD_DEFAULT_SETTINGS, 0])?;
        let settings = [
            (SETTING_WIRELESS_VERSION, 2),
            (SETTING_LEFT_TOUCHPAD, TOUCHPAD_NONE),
            (SETTING_RIGHT_TOUCHPAD, TOUCHPAD_NONE),
            (SETTING_SMOOTH_MOUSE, 0),
        ];
        self.set_settings(device, &settings)
    }

    fn handle_packet(&mut self, device: &dyn HidDevice, joystick: &mut Joystick, data: &[u8]) {
        if let Some(is_connected) = wireless_event(data) {
            self.set_connected(device, is_connected);
        } else if self.state.read(data) {
            if !self.is_connected {
                // The packet that told it is lost.
                self.set_connected(device, true);
                return;
            }
            self.state.send(joystick);
            if self.has_sensors_on {
                self.send_sensors(joystick);
            }
        }
    }

    fn set_connected(&mut self, device: &dyn HidDevice, is_connected: bool) {
        if is_connected && !self.is_connected {
            // Lets a controller stay that is just being paired.
            if let Err(err) = self.send(device, &[DONGLE_COMMIT_DEVICE]) {
                log::debug!("could not confirm a Steam Controller: {err}");
            }
        }
        self.is_connected = is_connected;
    }

    fn send_sensors(&mut self, joystick: &mut Joystick) {
        self.sensor_time += Duration::from_micros(self.interval.into());
        let scaled = |value: i16, max: f32| f32::from(value) / 32768.0 * max;
        let [x, y, z] = self
            .state
            .gyroscope
            .map(|value| scaled(value, 2000f32.to_radians()));
        joystick.send_sensor(Sensor::Gyroscope, self.sensor_time, [x, z, y]);
        let [x, y, z] = self
            .state
            .acceleration
            .map(|value| scaled(value, 2.0 * GRAVITY));
        joystick.send_sensor(Sensor::Accelerometer, self.sensor_time, [x, z, -y]);
    }
}

impl Driver for SteamController {
    fn joystick(&self) -> Joystick {
        let mut joystick = Joystick::new_gamepad(BUTTONS.len());
        let rate = 1_000_000.0 / self.interval as f32;
        joystick.add_sensor(Sensor::Gyroscope, rate);
        joystick.add_sensor(Sensor::Accelerometer, rate);
        joystick
    }

    fn is_connected(&self) -> bool {
        self.is_connected
    }

    fn open(&mut self, device: &dyn HidDevice, _: usize) {
        self.has_sensors_on = false;
        self.assembler = Assembler::default();
        self.state = State::default();
        if let Err(err) = self.reset(device) {
            log::warn!("could not set up a Steam Controller: {err}");
        }
    }

    /// Makes it a mouse and keyboard again.
    fn close(&mut self, device: &dyn HidDevice) {
        let result = self
            .send(device, &[SET_DEFAULT_DIGITAL_MAPPINGS])
            .and_then(|()| self.send(device, &[LOAD_DEFAULT_SETTINGS, 0]))
            .and_then(|()| self.set_settings(device, &[(SETTING_RIGHT_TOUCHPAD, TOUCHPAD_MOUSE)]));
        if let Err(err) = result {
            log::debug!("could not make a Steam Controller a mouse again: {err}");
        }
    }

    fn update(
        &mut self,
        device: &dyn HidDevice,
        joystick: &mut Joystick,
        _: Duration,
    ) -> io::Result<()> {
        let mut data = [0; REPORT_LENGTH];
        let was_connected = self.is_connected;
        while self.is_connected == was_connected {
            let size = device.read(&mut data, Duration::ZERO)?;
            if size == 0 {
                break;
            }
            let data = &data[..size];
            if !self.is_bluetooth {
                self.handle_packet(device, joystick, data);
            } else if let Some(packet) = self.assembler.push(data) {
                self.handle_packet(device, joystick, &packet);
            }
        }
        Ok(())
    }

    fn set_sensors_enabled(&mut self, device: &dyn HidDevice, is_enabled: bool) -> io::Result<()> {
        let mode = if is_enabled { IMU_RAW } else { IMU_OFF };
        self.set_settings(device, &[(SETTING_IMU_MODE, mode)])?;
        self.has_sensors_on = is_enabled;
        Ok(())
    }

    /// The data is a whole feature report.
    fn send_effect(&mut self, device: &dyn HidDevice, data: &[u8]) -> io::Result<()> {
        if data.len() != FEATURE_LENGTH {
            return Err(io::ErrorKind::Unsupported.into());
        }
        // Without the 0 in front, which only a cable needs.
        self.send(device, &data[1..])
    }

    fn rumble(&mut self, _: u16, _: u16) -> Option<Vec<u8>> {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::hid::fake::FakeDevice;

    const WIRED: u16 = 0x1102;
    const BLUETOOTH: u16 = 0x1106;

    fn info(product_id: u16, bus: Bus, interface: Option<u8>) -> HidInfo {
        HidInfo {
            vendor_id: VENDOR_VALVE,
            product_id,
            bus,
            interface,
            ..Default::default()
        }
    }

    fn packet(kind: u8, number: u8, changes: &[(usize, &[u8])]) -> Vec<u8> {
        let mut data = vec![0; 64];
        data[..5].copy_from_slice(&[1, 0, kind, 60, number]);
        for (at, bytes) in changes {
            data[*at..at + bytes.len()].copy_from_slice(bytes);
        }
        data
    }

    fn update(driver: &mut dyn Driver, device: &FakeDevice, joystick: &mut Joystick) {
        driver.update(device, joystick, Duration::ZERO).unwrap();
    }

    fn sent(device: &FakeDevice) -> Vec<Vec<u8>> {
        std::mem::take(&mut *device.features_sent.lock().unwrap())
    }

    #[test]
    fn interfaces_with_controllers() {
        assert!(is_supported(&info(WIRED, Bus::Usb, Some(2))));
        assert!(!is_supported(&info(WIRED, Bus::Usb, Some(1))));
        assert!(is_supported(&info(BLUETOOTH, Bus::Bluetooth, None)));
        let dongle = |interface| info(STEAM_CONTROLLER_DONGLE, Bus::Usb, interface);
        assert!(!is_supported(&dongle(Some(0))));
        assert!(is_supported(&dongle(Some(1))));
        assert!(is_supported(&dongle(Some(4))));
        assert!(!is_supported(&dongle(None)));
    }

    #[test]
    fn every_button() {
        for (button, mask) in BUTTONS.into_iter().enumerate() {
            let mut state = State::default();
            let bits = &mask.to_le_bytes()[..3];
            assert!(state.read(&packet(PACKET_STATE, 1, &[(8, bits)])));
            let mut joystick = Joystick::new_gamepad(BUTTONS.len());
            state.send(&mut joystick);
            let down = joystick.buttons().iter().position(|&is_down| is_down);
            assert_eq!(down, Some(button));
            assert_eq!(joystick.buttons().iter().filter(|&&down| down).count(), 1);
        }
    }

    #[test]
    fn stick_and_touchpads() {
        let mut state = State::default();
        let position = [0x10, 0x27, 0xf0, 0xd8];
        let bits = |mask: u32| mask.to_le_bytes();
        let both = TOUCHPAD_AND_STICK;
        let mut read = |number, mask: u32, position: [u8; 4]| {
            let bits = bits(mask);
            assert!(state.read(&packet(
                PACKET_STATE,
                number,
                &[(8, &bits[..3]), (16, &position)]
            )));
            (state.stick, state.buttons & STICK_CLICK != 0)
        };
        let stick = [10000, -10000];
        assert_eq!(read(1, 0, position), (stick, false));
        // The touchpad's turn doesn't move the stick.
        let touch = both | LEFT_TOUCHPAD_TOUCH;
        assert_eq!(read(2, touch, [1; 4]), (stick, false));
        assert_eq!(read(3, LEFT_TOUCHPAD_TOUCH, [1; 4]), ([0, 0], false));
        // The old click.
        assert_eq!(read(4, LEFT_TOUCHPAD_CLICK, position), (stick, true));
        let click = both | LEFT_TOUCHPAD_CLICK;
        assert_eq!(read(5, click, position), (stick, false));

        assert_eq!(turned([10000, 0], false), [9659, 2588]);
        assert_eq!(turned([0, 0], true), [1000, 1000]);
        assert_eq!(turned([32767, 32767], true), [24169, 32767]);

        let mut state = State::default();
        state.read(&packet(PACKET_STATE, 1, &[(11, &[255, 0])]));
        let mut joystick = Joystick::new_gamepad(BUTTONS.len());
        state.send(&mut joystick);
        let axes: Vec<_> = joystick.axes().collect();
        // The -1 that Y has at rest is too little to count as a movement.
        assert_eq!(axes, [0, 0, 0, 0, 32766, -32768]);
        // The same packet again.
        assert!(!state.read(&packet(PACKET_STATE, 1, &[(11, &[0, 0])])));
    }

    #[test]
    fn sets_up_and_leaves_a_wired_controller() {
        let device = FakeDevice::default();
        let mut answer = vec![0; 65];
        answer[1..14].copy_from_slice(&[0x83, 10, 1, 0, 0, 0, 0, 11, 0x88, 0x13, 0, 0, 0]);
        device.set_feature(&answer);
        let start = start(&info(WIRED, Bus::Usb, Some(2)), &device).unwrap();
        assert_eq!(start.serial.as_deref(), Some(""));
        let mut driver = start.driver;
        assert!(driver.is_connected());
        driver.open(&device, 0);
        let messages = sent(&device);
        assert!(messages.iter().all(|message| message.len() == 65));
        let starts: Vec<_> = messages.iter().map(|message| message[1]).collect();
        assert_eq!(starts, [0x83, 0x81, 0x8e, 0x87]);
        assert_eq!(
            messages[3][..15],
            [0, 0x87, 12, 49, 2, 0, 7, 7, 0, 8, 7, 0, 24, 0, 0]
        );

        let mut joystick = driver.joystick();
        assert_eq!(joystick.sensor_rate(Sensor::Gyroscope), Some(200.0));
        joystick.enable_sensor(Sensor::Gyroscope, true);
        joystick.enable_sensor(Sensor::Accelerometer, true);
        driver.set_sensors_enabled(&device, true).unwrap();
        assert_eq!(sent(&device)[0][..6], [0, 0x87, 3, 48, 0x18, 0]);
        let half = 16384i16.to_le_bytes();
        device.push(&packet(PACKET_STATE, 1, &[(30, &half), (38, &half)]));
        update(&mut *driver, &device, &mut joystick);
        let acceleration = joystick.sensor_data(Sensor::Accelerometer);
        assert_eq!(acceleration, Some([0.0, 0.0, -GRAVITY]));
        let speed = 1000f32.to_radians();
        let gyroscope = joystick.sensor_data(Sensor::Gyroscope);
        assert_eq!(gyroscope, Some([0.0, speed, 0.0]));

        driver.close(&device);
        let messages = sent(&device);
        assert_eq!(messages[0][1], 0x85);
        assert_eq!(messages[1][1], 0x8e);
        assert_eq!(messages[2][..6], [0, 0x87, 3, 8, 0, 0]);
    }

    #[test]
    fn dongles_tell_when_a_controller_comes() {
        let device = FakeDevice::default();
        let dongle = info(STEAM_CONTROLLER_DONGLE, Bus::Usb, Some(1));
        let event = |event| packet(PACKET_WIRELESS, event, &[]);
        device.push(&event(2));
        assert!(start(&dongle, &device).unwrap().driver.is_connected());
        device.push(&event(1));
        let mut driver = start(&dongle, &device).unwrap().driver;
        assert!(!driver.is_connected());
        let mut joystick = driver.joystick();
        sent(&device);
        for (report, is_connected) in [
            (event(2), true),
            (event(1), false),
            (packet(PACKET_STATE, 1, &[]), true),
        ] {
            device.push(&report);
            update(&mut *driver, &device, &mut joystick);
            assert_eq!(driver.is_connected(), is_connected);
            let confirmed = sent(&device).iter().any(|message| message[1] == 0xb3);
            assert_eq!(confirmed, is_connected);
        }
    }

    #[test]
    fn bluetooth_has_segments() {
        let device = FakeDevice::default();
        // As Windows has it, with the id twice.
        let mut answer = vec![0; 21];
        answer[..10].copy_from_slice(&[3, 3, 0xc0, 0x83, 5, 11, 0x88, 0x13, 0, 0]);
        device.set_feature(&answer);
        let bluetooth = info(BLUETOOTH, Bus::Bluetooth, None);
        let mut driver = start(&bluetooth, &device).unwrap().driver;
        driver.open(&device, 0);
        let mut joystick = driver.joystick();
        assert_eq!(joystick.sensor_rate(Sensor::Gyroscope), Some(200.0));
        let messages = sent(&device);
        assert_eq!(messages.len(), 4);
        assert_eq!(messages[3][..6], [3, 0xc0, 0x87, 12, 49, 2]);
        assert_eq!(messages[3].len(), 20);

        // Buttons, triggers, stick, right touchpad and gyroscope.
        let mut state = vec![0xb4, 0x0a, 0x80, 0, 0x10, 255, 0];
        for value in [1000i16, -1000, 0, 0, 1, 2, 3] {
            state.extend(value.to_le_bytes());
        }
        state.resize(36, 0);
        let first = [&[3, 0x80][..], &state[..18]].concat();
        let second = [&[3, 0xc1][..], &state[18..]].concat();
        // One that has lost its start is left out.
        for segment in [&second, &first] {
            device.push(segment);
        }
        update(&mut *driver, &device, &mut joystick);
        assert!(!joystick.buttons()[0]);
        device.push(&second);
        update(&mut *driver, &device, &mut joystick);
        assert!(joystick.buttons()[0]);
        let axes: Vec<_> = joystick.axes().collect();
        assert_eq!(axes, [1000, 999, 1000, !1000, 32766, -32768]);
    }

    #[test]
    fn strange_reports_do_no_harm() {
        for bus in [Bus::Usb, Bus::Bluetooth] {
            let device = FakeDevice::default();
            device.set_feature(&[0xff; 21]);
            let mut driver = start(&info(BLUETOOTH, bus, Some(2)), &device)
                .unwrap()
                .driver;
            driver.open(&device, 0);
            let mut joystick = driver.joystick();
            for len in 1..=REPORT_LENGTH {
                for start in [&[1, 0, 1][..], &[1, 0, 7], &[3, 0xff], &[3, 0x80], &[0xf4]] {
                    let mut report = vec![0xff; len.max(start.len())];
                    report[..start.len()].copy_from_slice(start);
                    device.push(&report);
                }
            }
            update(&mut *driver, &device, &mut joystick);
        }
    }

    #[test]
    fn raw_feature_reports() {
        for (product_id, bus, count) in [(WIRED, Bus::Usb, 1), (BLUETOOTH, Bus::Bluetooth, 4)] {
            let mut info = info(product_id, bus, Some(2));
            info.serial = "1".to_owned();
            let device = FakeDevice::default();
            let mut answer = vec![0; 65];
            answer[1..14].copy_from_slice(&[0x83, 10, 1, 0, 0, 0, 0, 11, 0x88, 0x13, 0, 0, 0]);
            device.set_feature(&answer);
            let mut driver = start(&info, &device).unwrap().driver;
            sent(&device);
            assert!(driver.send_effect(&device, &[0; 64]).is_err());
            assert!(sent(&device).is_empty());
            let mut data = vec![7; 65];
            data[0] = 0;
            driver.send_effect(&device, &data).unwrap();
            let reports = sent(&device);
            assert_eq!(reports.len(), count);
            if bus == Bus::Usb {
                assert_eq!(reports, [data]);
            }
        }
    }
}
