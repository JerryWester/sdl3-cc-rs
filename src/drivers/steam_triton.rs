//! The Steam Controller of 2026, which SDL calls Triton. Translated from SDL's
//! `SDL_hidapi_steam_triton.c`.
//!
//! It comes with a cable, over Bluetooth or through a dongle. A dongle is there
//! without a controller too, and has one HID device for each that it can have.

use std::io;
use std::time::Duration;

use super::{Driver, Start, read_i16, read_u16, touch_from_center};
use crate::hid::{HidDevice, HidInfo, PACKET_LENGTH};
use crate::ids::*;
use crate::joystick::{Joystick, hat};
use crate::types::{Battery, Button, PowerState, Sensor};

const REPORT_STATE: u8 = 0x42;
const REPORT_BATTERY: u8 = 0x43;
const REPORT_STATE_BLUETOOTH: u8 = 0x45;
const REPORT_WIRELESS_X: u8 = 0x46;
const REPORT_STATE_SHORT_TIME: u8 = 0x47;
const REPORT_WIRELESS: u8 = 0x79;
/// The length of both kinds of state, with the id.
const STATE_LENGTH: usize = 46;

const REPORT_RUMBLE: u8 = 0x80;

const FEATURE_LENGTH: usize = 64;
const SET_SETTINGS: u8 = 0x87;
/// Whether the controller acts as a mouse and keyboard.
const SETTING_LIZARD_MODE: u8 = 9;
const SETTING_IMU_MODE: u8 = 48;
const IMU_OFF: u16 = 0;
/// Accelerometer and gyroscope.
const IMU_RAW: u16 = 0x0008 | 0x0010;

/// The controller turns into a mouse again if it isn't told to stay a gamepad.
const MAINTENANCE_INTERVAL: Duration = Duration::from_secs(3);
/// It stops to rumble after about 50 ms.
const RUMBLE_RESEND: Duration = Duration::from_millis(40);
/// What SDL's authors have measured.
const SENSOR_INTERVAL_US: f32 = 4032.0;
const GRAVITY: f32 = 9.80665;

/// The bits of the joystick's buttons, in their order. Those from 11 on are the
/// quick access button, R4, L4, R5, L5, the touchpads' clicks, and touches of
/// the sticks and the grips. Of each pair the right one is first.
const BUTTONS: [u32; 22] = {
    let mut buttons = [0; 22];
    buttons[Button::South as usize] = 0x0000_0001;
    buttons[Button::East as usize] = 0x0000_0002;
    buttons[Button::West as usize] = 0x0000_0004;
    buttons[Button::North as usize] = 0x0000_0008;
    buttons[Button::Back as usize] = 0x0000_4000;
    buttons[Button::Guide as usize] = 0x0001_0000;
    buttons[Button::Start as usize] = 0x0000_0040;
    buttons[Button::LeftStick as usize] = 0x0000_8000;
    buttons[Button::RightStick as usize] = 0x0000_0020;
    buttons[Button::LeftShoulder as usize] = 0x0008_0000;
    buttons[Button::RightShoulder as usize] = 0x0000_0200;
    buttons[11] = 0x0000_0010;
    buttons[12] = 0x0000_0080;
    buttons[13] = 0x0002_0000;
    buttons[14] = 0x0000_0100;
    buttons[15] = 0x0004_0000;
    buttons[16] = 0x0040_0000;
    buttons[17] = 0x0400_0000;
    buttons[18] = 0x0010_0000;
    buttons[19] = 0x0100_0000;
    buttons[20] = 0x1000_0000;
    buttons[21] = 0x2000_0000;
    buttons
};

/// Touches of the left touchpad and the right one.
const TOUCHES: [u32; 2] = [0x0200_0000, 0x0020_0000];

const HATS: [(u32, u8); 4] = [
    (0x2000, hat::UP),
    (0x0400, hat::DOWN),
    (0x1000, hat::LEFT),
    (0x0800, hat::RIGHT),
];

fn is_dongle(product_id: u16) -> bool {
    matches!(product_id, STEAM_PROTEUS_DONGLE | STEAM_NEREID_DONGLE)
}

pub(super) fn is_supported(info: &HidInfo) -> bool {
    info.vendor_id == VENDOR_VALVE
        && match info.product_id {
            STEAM_CONTROLLER_2 | STEAM_CONTROLLER_2_BT => true,
            // The others are for the dongle itself.
            id => is_dongle(id) && matches!(info.interface, Some(2..=5)),
        }
}

struct Triton {
    is_connected: bool,
    has_sensors_on: bool,
    /// When the controller was last told to stay a gamepad.
    maintained_at: Option<Duration>,
    /// The controller's clock at the last use of the sensors.
    last_tick: u32,
    sensor_time: Duration,
    /// The kinds of reports that have come, to log one of each.
    known_reports: Vec<u8>,
}

pub(super) fn start(info: &HidInfo, _: &dyn HidDevice) -> Option<Start> {
    Some(Start {
        driver: Box::new(Triton {
            is_connected: !is_dongle(info.product_id),
            has_sensors_on: false,
            maintained_at: None,
            last_tick: 0,
            sensor_time: Duration::ZERO,
            known_reports: Vec::new(),
        }),
        name: Some("Steam Controller"),
        serial: None,
        kind: None,
        ids: None,
        guid_type: 0,
        guid_version: None,
        mapping: None,
    })
}

fn set_settings(device: &dyn HidDevice, settings: &[(u8, u16)]) -> io::Result<()> {
    let mut data = [0; FEATURE_LENGTH];
    data[..3].copy_from_slice(&[1, SET_SETTINGS, settings.len() as u8 * 3]);
    for (bytes, (setting, value)) in data[3..].chunks_mut(3).zip(settings) {
        let [low, high] = value.to_le_bytes();
        bytes.copy_from_slice(&[*setting, low, high]);
    }
    device.send_feature_report(&data)
}

impl Triton {
    fn set_connected(&mut self, is_connected: bool) {
        if self.is_connected != is_connected {
            self.is_connected = is_connected;
            self.has_sensors_on = false;
            self.maintained_at = None;
        }
    }

    fn maintain(&mut self, device: &dyn HidDevice, now: Duration) {
        if self
            .maintained_at
            .is_some_and(|last| now < last + MAINTENANCE_INTERVAL)
        {
            return;
        }
        self.maintained_at = Some(now);
        let settings = [(SETTING_LIZARD_MODE, 0), (SETTING_IMU_MODE, IMU_RAW)];
        let count = if self.has_sensors_on { 2 } else { 1 };
        if let Err(err) = set_settings(device, &settings[..count]) {
            log::debug!("could not keep a Steam Controller from being a mouse: {err}");
        }
    }

    fn handle_report(&mut self, joystick: &mut Joystick, data: &[u8]) {
        if !self.known_reports.contains(&data[0]) {
            self.known_reports.push(data[0]);
            log::debug!(
                "first report {:#04x} of a Steam Controller: {data:02x?}",
                data[0]
            );
        }
        match data[0] {
            REPORT_STATE | REPORT_STATE_BLUETOOTH | REPORT_STATE_SHORT_TIME => {
                if !self.is_connected {
                    self.set_connected(true);
                } else if data.len() >= STATE_LENGTH {
                    handle_state(joystick, data);
                    self.handle_sensors(joystick, data);
                }
            }
            REPORT_BATTERY if data.len() >= 15 && self.is_connected => {
                let state = match data[1] {
                    1 => PowerState::Discharging,
                    2 => PowerState::Charging,
                    4 => PowerState::Charged,
                    _ => return,
                };
                let percent = data[2].min(100);
                joystick.send_battery(Battery { state, percent });
            }
            REPORT_WIRELESS | REPORT_WIRELESS_X if data.len() >= 2 => match data[1] {
                1 => self.set_connected(false),
                2 => self.set_connected(true),
                _ => {}
            },
            _ => {}
        }
    }

    fn handle_sensors(&mut self, joystick: &mut Joystick, data: &[u8]) {
        if !self.has_sensors_on {
            return;
        }
        // SDL gets this wrong when the short clock starts again at 0.
        let (tick, microseconds) = if data[0] == REPORT_STATE_SHORT_TIME {
            let tick = u16::from_le_bytes([data[32], data[33]]);
            let passed = tick.wrapping_sub(self.last_tick as u16);
            (tick.into(), u32::from(passed) * 32)
        } else {
            let tick = u32::from_le_bytes([data[30], data[31], data[32], data[33]]);
            (tick, tick.wrapping_sub(self.last_tick))
        };
        if tick == self.last_tick {
            return;
        }
        self.last_tick = tick;
        self.sensor_time += Duration::from_micros(microseconds.into());

        // The controller has Z where SDL has Y.
        let rotated = |at: usize, max: f32| {
            let scaled = |at| f32::from(read_i16(data, at)) / 32768.0 * max;
            [scaled(at), scaled(at + 4), -scaled(at + 2)]
        };
        let gyroscope = rotated(40, 2000f32.to_radians());
        joystick.send_sensor(Sensor::Gyroscope, self.sensor_time, gyroscope);
        let acceleration = rotated(34, 2.0 * GRAVITY);
        joystick.send_sensor(Sensor::Accelerometer, self.sensor_time, acceleration);
    }
}

/// `HIDAPI_DriverSteamTriton_HandleGenericState`.
fn handle_state(joystick: &mut Joystick, data: &[u8]) {
    let pressed = u32::from_le_bytes([data[2], data[3], data[4], data[5]]);
    for (button, mask) in BUTTONS.into_iter().enumerate() {
        joystick.send_button(button, pressed & mask != 0);
    }
    let directions = HATS.iter().filter(|(mask, _)| pressed & mask != 0);
    joystick.send_hat(0, directions.fold(hat::CENTERED, |hat, (_, bit)| hat | bit));

    let trigger = |at| (i32::from(read_i16(data, at)) * 2 - 32768).max(-32768) as i16;
    let up = |at| read_i16(data, at).saturating_neg();
    joystick.send_axis(0, read_i16(data, 10));
    joystick.send_axis(1, up(12));
    joystick.send_axis(2, read_i16(data, 14));
    joystick.send_axis(3, up(16));
    joystick.send_axis(4, trigger(6));
    joystick.send_axis(5, trigger(8));

    // The short clock is in front of the touchpads.
    let start = if data[0] == REPORT_STATE_SHORT_TIME {
        20
    } else {
        18
    };
    for (touchpad, mask) in TOUCHES.into_iter().enumerate() {
        let at = start + 6 * touchpad;
        let (x, y) = (read_i16(data, at), read_i16(data, at + 2));
        let touch = touch_from_center(x, y, read_u16(data, at + 4));
        joystick.send_touch(touchpad, 0, (pressed & mask != 0).then_some(touch));
    }
}

impl Driver for Triton {
    fn joystick(&self) -> Joystick {
        let mut joystick = Joystick::new_gamepad(BUTTONS.len());
        let rate = 1_000_000.0 / SENSOR_INTERVAL_US;
        joystick.add_sensor(Sensor::Gyroscope, rate);
        joystick.add_sensor(Sensor::Accelerometer, rate);
        joystick.add_touchpad(1);
        joystick.add_touchpad(1);
        joystick
    }

    fn is_connected(&self) -> bool {
        self.is_connected
    }

    fn update(
        &mut self,
        device: &dyn HidDevice,
        joystick: &mut Joystick,
        now: Duration,
    ) -> io::Result<()> {
        let mut data = [0; PACKET_LENGTH];
        let was_connected = self.is_connected;
        if was_connected {
            self.maintain(device, now);
        }
        while self.is_connected == was_connected {
            match device.read(&mut data, Duration::ZERO)? {
                0 => break,
                size => self.handle_report(joystick, &data[..size]),
            }
        }
        Ok(())
    }

    fn set_sensors_enabled(&mut self, device: &dyn HidDevice, is_enabled: bool) -> io::Result<()> {
        let mode = if is_enabled { IMU_RAW } else { IMU_OFF };
        set_settings(device, &[(SETTING_IMU_MODE, mode)])?;
        self.has_sensors_on = is_enabled;
        Ok(())
    }

    /// The data is a whole feature report.
    fn send_effect(&mut self, device: &dyn HidDevice, data: &[u8]) -> io::Result<()> {
        if data.len() != FEATURE_LENGTH {
            return Err(io::ErrorKind::Unsupported.into());
        }
        device.send_feature_report(data)
    }

    fn can_rumble(&self) -> bool {
        true
    }

    fn rumble(&mut self, low: u16, high: u16) -> Option<Vec<u8>> {
        let ([a, b], [c, d]) = (low.to_le_bytes(), high.to_le_bytes());
        // The zeros are the type, the intensity and the gain of each side.
        Some(vec![REPORT_RUMBLE, 0, 0, 0, a, b, 0, c, d, 0])
    }

    fn rumble_resend(&self) -> Duration {
        RUMBLE_RESEND
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::hid::fake::FakeDevice;

    fn info(product_id: u16, interface: Option<u8>) -> HidInfo {
        HidInfo {
            vendor_id: VENDOR_VALVE,
            product_id,
            interface,
            ..Default::default()
        }
    }

    fn state(id: u8, changes: &[(usize, &[u8])]) -> Vec<u8> {
        let mut report = vec![0; STATE_LENGTH];
        report[0] = id;
        for (at, bytes) in changes {
            report[*at..at + bytes.len()].copy_from_slice(bytes);
        }
        report
    }

    #[test]
    fn dongles_have_controllers_on_some_interfaces() {
        assert!(is_supported(&info(STEAM_CONTROLLER_2, None)));
        assert!(is_supported(&info(STEAM_CONTROLLER_2_BT, None)));
        for id in [STEAM_PROTEUS_DONGLE, STEAM_NEREID_DONGLE] {
            assert!(!is_supported(&info(id, None)));
            assert!(!is_supported(&info(id, Some(1))));
            assert!(is_supported(&info(id, Some(2))));
            assert!(is_supported(&info(id, Some(5))));
            assert!(!is_supported(&info(id, Some(6))));
        }
    }

    #[test]
    fn every_button_and_axis() {
        for (button, mask) in BUTTONS.into_iter().enumerate() {
            let mut joystick = Joystick::new_gamepad(BUTTONS.len());
            handle_state(
                &mut joystick,
                &state(REPORT_STATE, &[(2, &mask.to_le_bytes())]),
            );
            let down = joystick.buttons().iter().position(|&is_down| is_down);
            assert_eq!(down, Some(button));
            assert_eq!(joystick.buttons().iter().filter(|&&down| down).count(), 1);
        }
        // The others are touches of the touchpads and clicks of the triggers,
        // which SDL has no buttons for.
        let all = BUTTONS.into_iter().chain(HATS.map(|(mask, _)| mask));
        assert_eq!(all.fold(0, |all, mask| all ^ mask), 0x355f_ffff);

        let mut joystick = Joystick::new_gamepad(BUTTONS.len());
        let axes: Vec<u8> = [0i16, 32767, 32767, 32767, -32768, -32768]
            .into_iter()
            .flat_map(i16::to_le_bytes)
            .collect();
        let report = state(REPORT_STATE, &[(2, &[0, 0x28, 0, 0]), (6, &axes)]);
        handle_state(&mut joystick, &report);
        let axes: Vec<_> = joystick.axes().collect();
        assert_eq!(axes, [32767, -32767, -32768, 32767, -32768, 32766]);
        assert_eq!(joystick.hats(), [hat::UP | hat::RIGHT]);
    }

    #[test]
    fn both_clocks_of_the_sensors() {
        let device = FakeDevice::default();
        let mut driver = start(&info(STEAM_CONTROLLER_2, None), &device)
            .unwrap()
            .driver;
        let mut joystick = driver.joystick();
        joystick.enable_sensor(Sensor::Accelerometer, true);
        driver.set_sensors_enabled(&device, true).unwrap();
        let written = device.features_sent.lock().unwrap().clone();
        assert_eq!(written[0][..7], [1, 0x87, 3, 48, 0x18, 0, 0]);
        assert_eq!(written[0].len(), 64);

        let down = 16384i16.to_le_bytes();
        let mut times = Vec::new();
        for report in [
            state(REPORT_STATE_SHORT_TIME, &[(32, &[0xff, 0xff]), (38, &down)]),
            state(REPORT_STATE_SHORT_TIME, &[(32, &[1, 0]), (38, &down)]),
            state(REPORT_STATE_SHORT_TIME, &[(32, &[1, 0])]),
            state(REPORT_STATE, &[(30, &[101, 0, 0, 0])]),
        ] {
            device.push(&report);
            driver
                .update(&device, &mut joystick, Duration::ZERO)
                .unwrap();
            for change in joystick.take_changes() {
                if let crate::joystick::Change::Sensor {
                    data, sensor_time, ..
                } = change
                {
                    times.push((sensor_time.as_micros(), data[1]));
                }
            }
        }
        let start = 0xffff * 32;
        assert_eq!(
            times,
            [(start, GRAVITY), (start + 64, GRAVITY), (start + 164, 0.0)]
        );
    }

    #[test]
    fn strange_reports_do_no_harm() {
        let device = FakeDevice::default();
        let mut driver = start(&info(STEAM_CONTROLLER_2, None), &device)
            .unwrap()
            .driver;
        let mut joystick = driver.joystick();
        driver.set_sensors_enabled(&device, true).unwrap();
        for id in 0..=255 {
            for len in 1..=64 {
                let mut report = vec![0xff; len];
                report[0] = id;
                device.push(&report);
            }
        }
        driver
            .update(&device, &mut joystick, Duration::ZERO)
            .unwrap();
        assert!(driver.is_connected());
    }

    #[test]
    fn fingers_on_both_touchpads() {
        let mut pads = Vec::new();
        for value in [16384i16, 16384, 16384, -32768, 0, 32767] {
            pads.extend(value.to_le_bytes());
        }
        let both = 0x0220_0000u32.to_le_bytes();
        for (id, at) in [(REPORT_STATE, 18), (REPORT_STATE_SHORT_TIME, 20)] {
            let device = FakeDevice::default();
            let info = info(STEAM_CONTROLLER_2, None);
            let mut driver = start(&info, &device).unwrap().driver;
            let mut joystick = driver.joystick();
            device.push(&state(id, &[(2, &both), (at, &pads)]));
            let result = driver.update(&device, &mut joystick, Duration::ZERO);
            result.unwrap();
            let [left, right] = [0, 1].map(|number| joystick.touchpads()[number][0]);
            assert!(left.is_down && right.is_down);
            assert_eq!((left.x, left.y, left.pressure), (0.75, 0.25, 0.5));
            assert_eq!((right.x, right.y), (0.0, 0.5));

            device.push(&state(id, &[]));
            let result = driver.update(&device, &mut joystick, Duration::ZERO);
            result.unwrap();
            let left = joystick.touchpads()[0][0];
            assert_eq!((left.is_down, left.x, left.y), (false, 0.75, 0.25));

            assert!(driver.send_effect(&device, &[1; 65]).is_err());
            driver.send_effect(&device, &[1; 64]).unwrap();
            assert!(device.features_sent.lock().unwrap().contains(&vec![1; 64]));
        }
    }
}
