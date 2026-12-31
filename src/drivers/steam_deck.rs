//! The Steam Deck's built-in controls, translated from SDL's
//! `SDL_hidapi_steamdeck.c`.
//!
//! While Steam runs, it reads them itself and has a virtual controller for
//! games.

use std::io;
use std::time::Duration;

use super::{Driver, Start, read_i16, read_u16, touch_from_center};
use crate::hid::{HidDevice, HidInfo, PACKET_LENGTH};
use crate::ids::*;
use crate::joystick::{Joystick, hat};
use crate::types::{Button, Sensor};

/// The length of all feature reports, with the 0 that they start with.
const FEATURE_LENGTH: usize = 65;
const CLEAR_DIGITAL_MAPPINGS: u8 = 0x81;
const SET_SETTINGS: u8 = 0x87;
const TRIGGER_RUMBLE: u8 = 0xeb;

const SETTING_LEFT_TOUCHPAD: u8 = 7;
const SETTING_RIGHT_TOUCHPAD: u8 = 8;
const SETTING_SMOOTH_MOUSE: u8 = 24;
const SETTING_LEFT_CLICK_PRESSURE: u8 = 52;
const SETTING_RIGHT_CLICK_PRESSURE: u8 = 53;
const TOUCHPAD_NONE: u16 = 7;

/// A version of 1 with two bytes, the kind of state and its length.
const STATE_HEADER: [u8; 4] = [1, 0, 9, 64];

/// The controls turn into a mouse and keyboard again if they aren't told to
/// stay a gamepad. SDL does it every 200 updates.
const MAINTENANCE_INTERVAL: Duration = Duration::from_secs(2);
/// The mouse and the keyboard have the same ids, but send nothing.
const FIRST_REPORT_TIMEOUT: Duration = Duration::from_millis(16);
/// USB says 1 ms, but this is what really comes.
const REPORT_INTERVAL: Duration = Duration::from_millis(4);
const GRAVITY: f32 = 9.80665;

/// The bits of the joystick's buttons, in their order. Those from 11 on are the
/// quick access button, R4, L4, R5, L5, the touchpads' clicks and touches of
/// the sticks. Of each pair the right one is first.
const BUTTONS: [u64; 20] = {
    let mut buttons = [0; 20];
    buttons[Button::South as usize] = 0x0000_0080;
    buttons[Button::East as usize] = 0x0000_0020;
    buttons[Button::West as usize] = 0x0000_0040;
    buttons[Button::North as usize] = 0x0000_0010;
    buttons[Button::Back as usize] = 0x0000_1000;
    buttons[Button::Guide as usize] = 0x0000_2000;
    buttons[Button::Start as usize] = 0x0000_4000;
    buttons[Button::LeftStick as usize] = 0x0040_0000;
    buttons[Button::RightStick as usize] = 0x0400_0000;
    buttons[Button::LeftShoulder as usize] = 0x0000_0008;
    buttons[Button::RightShoulder as usize] = 0x0000_0004;
    buttons[11] = 0x0004_0000 << 32;
    buttons[12] = 0x0000_0400 << 32;
    buttons[13] = 0x0000_0200 << 32;
    buttons[14] = 0x0001_0000;
    buttons[15] = 0x0000_8000;
    buttons[16] = 0x0004_0000;
    buttons[17] = 0x0002_0000;
    buttons[18] = 0x0000_8000 << 32;
    buttons[19] = 0x0000_4000 << 32;
    buttons
};

/// Touches of the left touchpad and the right one.
const TOUCHES: [u64; 2] = [0x0008_0000, 0x0010_0000];

const HATS: [(u64, u8); 4] = [
    (0x0100, hat::UP),
    (0x0200, hat::RIGHT),
    (0x0400, hat::LEFT),
    (0x0800, hat::DOWN),
];

pub(super) fn is_supported(info: &HidInfo) -> bool {
    (info.vendor_id, info.product_id) == (VENDOR_VALVE, STEAM_DECK)
}

struct SteamDeck {
    maintained_at: Option<Duration>,
    sensor_time: Duration,
}

pub(super) fn start(_: &HidInfo, device: &dyn HidDevice) -> Option<Start> {
    let mut data = [0; PACKET_LENGTH];
    if let Ok(0) = device.read(&mut data, FIRST_REPORT_TIMEOUT) {
        return None;
    }
    if let Err(err) = stop_being_a_mouse(device) {
        log::debug!("could not set up the controls of a Steam Deck: {err}");
        return None;
    }
    Some(Start {
        driver: Box::new(SteamDeck {
            maintained_at: None,
            sensor_time: Duration::ZERO,
        }),
        name: Some("Steam Deck"),
        serial: None,
        kind: None,
        ids: None,
        guid_type: 0,
        guid_version: None,
        mapping: None,
    })
}

fn send_feature(device: &dyn HidDevice, start: &[u8]) -> io::Result<()> {
    device.send_feature_report(&feature(start))
}

fn feature(start: &[u8]) -> Vec<u8> {
    let mut data = vec![0];
    data.extend(start);
    data.resize(FEATURE_LENGTH, 0);
    data
}

fn set_settings(device: &dyn HidDevice, settings: &[(u8, u16)]) -> io::Result<()> {
    let mut data = vec![SET_SETTINGS, settings.len() as u8 * 3];
    for (setting, value) in settings {
        data.push(*setting);
        data.extend(value.to_le_bytes());
    }
    send_feature(device, &data)
}

/// `DisableDeckLizardMode`.
fn stop_being_a_mouse(device: &dyn HidDevice) -> io::Result<()> {
    send_feature(device, &[CLEAR_DIGITAL_MAPPINGS])?;
    set_settings(
        device,
        &[
            (SETTING_SMOOTH_MOUSE, 0),
            (SETTING_LEFT_TOUCHPAD, TOUCHPAD_NONE),
            (SETTING_RIGHT_TOUCHPAD, TOUCHPAD_NONE),
            (SETTING_LEFT_CLICK_PRESSURE, 0xffff),
            (SETTING_RIGHT_CLICK_PRESSURE, 0xffff),
        ],
    )?;
    // The answer to this is of no use, but would be in the way later.
    let _ = device.feature_report(&mut [0; FEATURE_LENGTH]);
    Ok(())
}

/// `FeedDeckLizardWatchdog`.
fn stay_a_gamepad(device: &dyn HidDevice) -> io::Result<()> {
    send_feature(device, &[CLEAR_DIGITAL_MAPPINGS])?;
    set_settings(device, &[(SETTING_RIGHT_TOUCHPAD, TOUCHPAD_NONE)])
}

impl SteamDeck {
    fn handle_state(&mut self, joystick: &mut Joystick, data: &[u8; PACKET_LENGTH]) {
        let pressed = u64::from_le_bytes(std::array::from_fn(|index| data[8 + index]));
        for (button, mask) in BUTTONS.into_iter().enumerate() {
            joystick.send_button(button, pressed & mask != 0);
        }
        let directions = HATS.iter().filter(|(mask, _)| pressed & mask != 0);
        joystick.send_hat(0, directions.fold(hat::CENTERED, |hat, (_, bit)| hat | bit));

        let value = |at| read_i16(data, at);
        let trigger = |at| (i32::from(value(at)) * 2 - 32768).max(-32768) as i16;
        joystick.send_axis(0, value(48));
        joystick.send_axis(1, value(50).saturating_neg());
        joystick.send_axis(2, value(52));
        joystick.send_axis(3, value(54).saturating_neg());
        joystick.send_axis(4, trigger(44));
        joystick.send_axis(5, trigger(46));

        for (touchpad, mask) in TOUCHES.into_iter().enumerate() {
            let at = 16 + 4 * touchpad;
            let pressure = read_u16(data, 56 + 2 * touchpad);
            let touch = touch_from_center(value(at), value(at + 2), pressure);
            joystick.send_touch(touchpad, 0, (pressed & mask != 0).then_some(touch));
        }

        self.sensor_time += REPORT_INTERVAL;
        // The Deck has Z where SDL has Y.
        let rotated = |at: usize, max: f32| {
            let scaled = |at| f32::from(value(at)) / 32768.0 * max;
            [scaled(at), scaled(at + 4), -scaled(at + 2)]
        };
        let gyroscope = rotated(30, 2000f32.to_radians());
        joystick.send_sensor(Sensor::Gyroscope, self.sensor_time, gyroscope);
        let acceleration = rotated(24, 2.0 * GRAVITY);
        joystick.send_sensor(Sensor::Accelerometer, self.sensor_time, acceleration);
    }
}

impl Driver for SteamDeck {
    fn joystick(&self) -> Joystick {
        let mut joystick = Joystick::new_gamepad(BUTTONS.len());
        let rate = 1.0 / REPORT_INTERVAL.as_secs_f32();
        joystick.add_sensor(Sensor::Gyroscope, rate);
        joystick.add_sensor(Sensor::Accelerometer, rate);
        joystick.add_touchpad(1);
        joystick.add_touchpad(1);
        joystick
    }

    fn update(
        &mut self,
        device: &dyn HidDevice,
        joystick: &mut Joystick,
        now: Duration,
    ) -> io::Result<()> {
        let last = *self.maintained_at.get_or_insert(now);
        if now >= last + MAINTENANCE_INTERVAL {
            self.maintained_at = Some(now);
            if let Err(err) = stay_a_gamepad(device) {
                log::debug!("could not keep a Steam Deck from being a mouse: {err}");
            }
        }
        let mut data = [0; PACKET_LENGTH];
        loop {
            match device.read(&mut data, Duration::ZERO)? {
                0 => return Ok(()),
                PACKET_LENGTH if data[..4] == STATE_HEADER => self.handle_state(joystick, &data),
                _ => {}
            }
        }
    }

    fn can_rumble(&self) -> bool {
        true
    }

    fn rumble(&mut self, low: u16, high: u16) -> Option<Vec<u8>> {
        const LEFT_GAIN: u8 = 2;
        let ([a, b], [c, d]) = (low.to_le_bytes(), high.to_le_bytes());
        // The zeros are the length, the type, the intensity and the right gain.
        let command = [TRIGGER_RUMBLE, 0, 0, 0, 0, a, b, c, d, LEFT_GAIN, 0];
        Some(feature(&command))
    }

    fn rumbles_with_features(&self) -> bool {
        true
    }

    /// The first byte is always 0.
    fn report_header_length(&self) -> usize {
        2
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::hid::fake::FakeDevice;

    fn info() -> HidInfo {
        HidInfo {
            vendor_id: VENDOR_VALVE,
            product_id: STEAM_DECK,
            ..Default::default()
        }
    }

    fn state(changes: &[(usize, &[u8])]) -> [u8; PACKET_LENGTH] {
        let mut report = [0; PACKET_LENGTH];
        report[..4].copy_from_slice(&STATE_HEADER);
        for (at, bytes) in changes {
            report[*at..at + bytes.len()].copy_from_slice(bytes);
        }
        report
    }

    #[test]
    fn the_mouse_is_no_gamepad() {
        assert!(is_supported(&info()));
        assert!(start(&info(), &FakeDevice::default()).is_none());
    }

    #[test]
    fn every_button() {
        let device = FakeDevice::default();
        device.push(&state(&[]));
        let mut driver = start(&info(), &device).unwrap().driver;
        for (button, mask) in BUTTONS.into_iter().enumerate() {
            let mut joystick = driver.joystick();
            device.push(&state(&[(8, &mask.to_le_bytes())]));
            let result = driver.update(&device, &mut joystick, Duration::ZERO);
            result.unwrap();
            let buttons = joystick.buttons().iter().enumerate();
            let pressed: Vec<_> = buttons.filter(|(_, down)| **down).map(|(n, _)| n).collect();
            assert_eq!(pressed, [button]);
        }
        // No two have the same bit.
        let all = BUTTONS.into_iter().chain(HATS.map(|(mask, _)| mask));
        assert_eq!(all.fold(0, |all, mask| all ^ mask).count_ones(), 24);
    }

    #[test]
    fn axes_and_sensors() {
        let device = FakeDevice::default();
        device.push(&state(&[]));
        let mut driver = start(&info(), &device).unwrap().driver;
        let mut joystick = driver.joystick();
        joystick.enable_sensor(Sensor::Accelerometer, true);
        let axes: Vec<u8> = [0i16, 32767, 32767, 32767, -32768, -32768]
            .into_iter()
            .flat_map(i16::to_le_bytes)
            .collect();
        let up = 16384i16.to_le_bytes();
        device.push(&state(&[(9, &[0x09]), (28, &up), (44, &axes)]));
        let result = driver.update(&device, &mut joystick, Duration::ZERO);
        result.unwrap();
        assert_eq!(joystick.hats(), [hat::UP | hat::DOWN]);
        let axes: Vec<_> = joystick.axes().collect();
        assert_eq!(axes, [32767, -32767, -32768, 32767, -32768, 32766]);
        let data = joystick.sensor_data(Sensor::Accelerometer).unwrap();
        assert_eq!(data, [0.0, GRAVITY, 0.0]);
    }

    #[test]
    fn it_has_to_be_told_to_stay_a_gamepad() {
        let device = FakeDevice::default();
        device.push(&state(&[]));
        let mut driver = start(&info(), &device).unwrap().driver;
        let sent = || std::mem::take(&mut *device.features_sent.lock().unwrap());
        let first = sent();
        assert!(first.iter().all(|report| report.len() == 65));
        assert_eq!(first[0][..3], [0, 0x81, 0]);
        assert_eq!(first[1][..9], [0, 0x87, 15, 24, 0, 0, 7, 7, 0]);
        let mut joystick = driver.joystick();
        for (seconds, count) in [(1, 0), (2, 0), (3, 2), (4, 0), (5, 2)] {
            let now = Duration::from_secs(seconds);
            driver.update(&device, &mut joystick, now).unwrap();
            assert_eq!(sent().len(), count);
        }
        let rumble = driver.rumble(0x1234, 0xff).unwrap();
        assert_eq!(rumble.len(), 65);
        assert_eq!(
            rumble[..12],
            [0, 0xeb, 0, 0, 0, 0, 0x34, 0x12, 0xff, 0, 2, 0]
        );
    }

    #[test]
    fn fingers_on_both_touchpads() {
        let device = FakeDevice::default();
        device.push(&state(&[]));
        let mut driver = start(&info(), &device).unwrap().driver;
        let mut joystick = driver.joystick();
        // Only the right one is touched.
        let positions = [0, 0x40, 0, 0x40, 0, 0x40, 0, 0xc0];
        let report = state(&[(10, &[0x10]), (16, &positions), (58, &[0, 0x40])]);
        device.push(&report);
        let result = driver.update(&device, &mut joystick, Duration::ZERO);
        result.unwrap();
        assert!(!joystick.touchpads()[0][0].is_down);
        let right = joystick.touchpads()[1][0];
        let expected = (true, 0.75, 0.75, 0.5);
        assert_eq!((right.is_down, right.x, right.y, right.pressure), expected);
    }
}
