//! Sony's controllers for the PlayStation 3, translated from SDL's
//! `SDL_hidapi_ps3.c`.
//!
//! As in SDL, this is only for macOS. Windows needs a driver for them, and
//! Linux has one. `ps3` has other companies' controllers.

use std::io;
use std::time::Duration;

use super::{Driver, Start, from_byte, hat_from_clock, send_buttons};
use crate::hid::{Bus, HidDevice, HidInfo, PACKET_LENGTH};
use crate::ids::*;
use crate::joystick::{Joystick, hat};
use crate::types::{Button, GamepadKind, Sensor};

const GRAVITY: f32 = 9.80665;

/// Where the report has how hard south, east, west, north, both shoulder
/// buttons, and up, down, left and right of the pad are pressed.
const PRESSURE: [usize; 10] = [24, 23, 25, 22, 20, 21, 14, 16, 17, 15];

const REPORT_STATE: u8 = 0x01;

pub(super) fn is_supported(info: &HidInfo) -> bool {
    cfg!(any(target_os = "macos", test))
        && [DS3, SHANWAN_DS3].contains(&(info.vendor_id, info.product_id))
}

struct Sixaxis {
    player: usize,
    motors: [u8; 2],
    /// Whether the light has been set, for which it has to send something first.
    has_light: bool,
}

pub(super) fn start(info: &HidInfo, device: &dyn HidDevice) -> Option<Start> {
    if info.bus == Bus::Bluetooth {
        // Makes it send reports.
        let _ = device.send_feature_report(&[0xf4, 0x42, 0x03, 0x00, 0x00]);
    } else {
        // Reading these does the same.
        let mut data = [0; 17];
        for (id, length) in [(0xf2, 17), (0xf5, 8)] {
            data.fill(0);
            data[0] = id;
            if let Err(err) = device.feature_report(&mut data[..length]) {
                log::debug!("could not start a PS3 controller: {err}");
                return None;
            }
        }
        let is_shanwan = info.vendor_id == SHANWAN_DS3.0
            || info
                .product
                .get(..7)
                .is_some_and(|name| name.eq_ignore_ascii_case("ShanWan"));
        if !is_shanwan {
            // Those could rumble forever.
            let _ = device.write(&data[..1]);
        }
    }
    Some(Start {
        driver: Box::new(Sixaxis {
            player: 0,
            motors: [0; 2],
            has_light: false,
        }),
        name: Some("PS3 Controller"),
        serial: None,
        kind: Some(GamepadKind::Ps3),
        ids: None,
        guid_type: 0,
        guid_version: None,
        mapping: None,
    })
}

impl Sixaxis {
    /// `HIDAPI_DriverPS3_UpdateEffects`.
    fn effects(&self) -> Vec<u8> {
        const LIGHT: [u8; 5] = [0xff, 0x27, 0x10, 0x00, 0x32];
        let [low, high] = self.motors;
        let light = 1 << (1 + self.player % 4);
        let mut report = vec![1, 1, 0xff, (high != 0).into(), 0xff, low, 0, 0, 0, 0, light];
        for _ in 0..4 {
            report.extend(LIGHT);
        }
        report.resize(49, 0);
        report
    }

    fn handle_state(&self, joystick: &mut Joystick, data: &[u8], now: Duration) {
        const BUTTONS: [(usize, u8, usize); 11] = [
            (2, 0x01, Button::Back as usize),
            (2, 0x02, Button::LeftStick as usize),
            (2, 0x04, Button::RightStick as usize),
            (2, 0x08, Button::Start as usize),
            (3, 0x04, Button::LeftShoulder as usize),
            (3, 0x08, Button::RightShoulder as usize),
            (3, 0x10, Button::North as usize),
            (3, 0x20, Button::East as usize),
            (3, 0x40, Button::South as usize),
            (3, 0x80, Button::West as usize),
            (4, 0x01, Button::Guide as usize),
        ];
        const HATS: [(u8, u8); 4] = [
            (0x10, hat::UP),
            (0x20, hat::RIGHT),
            (0x40, hat::DOWN),
            (0x80, hat::LEFT),
        ];
        send_buttons(joystick, data, &BUTTONS);
        let hats = HATS.iter().filter(|(mask, _)| data[2] & mask != 0);
        joystick.send_hat(0, hats.fold(hat::CENTERED, |hat, (_, bit)| hat | bit));
        let axes = [6, 7, 8, 9, 18, 19].into_iter().chain(PRESSURE);
        for (axis, at) in axes.enumerate() {
            joystick.send_axis(axis, from_byte(data[at]));
        }
        if joystick.has_enabled_sensor() && data.len() >= 47 {
            let [x, z, y] = [41, 43, 45].map(|at| {
                let value = i16::from_be_bytes([data[at], data[at + 1]]);
                (f32::from(value) - 511.0) / 113.0 * GRAVITY
            });
            joystick.send_sensor(Sensor::Accelerometer, now, [x, -y, -z]);
        }
    }

    /// From an adapter for controllers of the PlayStation 2,
    /// `HIDAPI_DriverPS3_HandleMiniStatePacket`.
    fn handle_short_state(joystick: &mut Joystick, data: &[u8]) {
        const BUTTONS: [(usize, u8, usize); 10] = [
            (4, 0x10, Button::North as usize),
            (4, 0x20, Button::East as usize),
            (4, 0x40, Button::South as usize),
            (4, 0x80, Button::West as usize),
            (5, 0x01, Button::LeftShoulder as usize),
            (5, 0x02, Button::RightShoulder as usize),
            (5, 0x10, Button::Back as usize),
            (5, 0x20, Button::Start as usize),
            (5, 0x40, Button::LeftStick as usize),
            (5, 0x80, Button::RightStick as usize),
        ];
        send_buttons(joystick, data, &BUTTONS);
        joystick.send_hat(0, hat_from_clock(data[4] & 0x0f));
        for (axis, at) in [2, 3, 0, 1].into_iter().enumerate() {
            joystick.send_axis(axis, from_byte(data[at]));
        }
        for (axis, mask) in [(4, 0x04), (5, 0x08)] {
            let is_down = data[5] & mask != 0;
            joystick.send_axis(axis, if is_down { i16::MAX } else { i16::MIN });
        }
    }
}

impl Driver for Sixaxis {
    fn joystick(&self) -> Joystick {
        let mut joystick = Joystick::new_gamepad(11);
        joystick.add_axes_at_min(PRESSURE.len());
        joystick.add_sensor(Sensor::Accelerometer, 100.0);
        joystick
    }

    fn open(&mut self, _: &dyn HidDevice, player: usize) {
        self.player = player;
        self.has_light = false;
    }

    fn set_player(&mut self, device: &dyn HidDevice, player: usize) {
        self.player = player;
        if let Err(err) = device.write(&self.effects()) {
            log::debug!("could not set the light of a PS3 controller: {err}");
        }
    }

    fn update(
        &mut self,
        device: &dyn HidDevice,
        joystick: &mut Joystick,
        now: Duration,
    ) -> io::Result<()> {
        let mut data = [0; PACKET_LENGTH];
        loop {
            match device.read(&mut data, Duration::ZERO)? {
                0 => return Ok(()),
                7 => Self::handle_short_state(joystick, &data[..7]),
                // Some are invalid.
                size @ 26.. if data[0] == REPORT_STATE && data[1] != 0xff => {
                    self.handle_state(joystick, &data[..size], now);
                }
                _ => continue,
            }
            if !self.has_light {
                self.has_light = true;
                self.set_player(device, self.player);
            }
        }
    }

    fn can_rumble(&self) -> bool {
        true
    }

    fn rumble(&mut self, low: u16, high: u16) -> Option<Vec<u8>> {
        self.motors = [low, high].map(|strength| (strength >> 8) as u8);
        Some(self.effects())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::hid::fake::FakeDevice;

    fn info(bus: Bus) -> HidInfo {
        HidInfo {
            vendor_id: DS3.0,
            product_id: DS3.1,
            bus,
            ..Default::default()
        }
    }

    fn read(reports: &[&[u8]]) -> (Joystick, FakeDevice) {
        let device = FakeDevice::default();
        let mut driver = start(&info(Bus::Bluetooth), &device).unwrap().driver;
        let mut joystick = driver.joystick();
        joystick.enable_sensor(Sensor::Accelerometer, true);
        driver.open(&device, 1);
        reports.iter().for_each(|report| device.push(report));
        driver
            .update(&device, &mut joystick, Duration::ZERO)
            .unwrap();
        (joystick, device)
    }

    #[test]
    fn it_has_to_be_started() {
        let (_, device) = read(&[]);
        assert_eq!(
            *device.features_sent.lock().unwrap(),
            [[0xf4, 0x42, 3, 0, 0]]
        );
        assert!(device.written.lock().unwrap().is_empty());
        let device = FakeDevice::default();
        assert!(is_supported(&info(Bus::Usb)));
        assert!(start(&info(Bus::Usb), &device).is_some());
        assert_eq!(*device.written.lock().unwrap(), [[0xf5]]);
    }

    #[test]
    fn a_report() {
        let mut report = [0; 49];
        for (at, byte) in report.iter_mut().enumerate() {
            *byte = at as u8;
        }
        report[..5].copy_from_slice(&[1, 0, 0x38, 0x40, 1]);
        // Flat on a table.
        report[41..47].copy_from_slice(&[1, 255, 1, 255 - 113, 1, 255]);
        let (joystick, device) = read(&[&report]);
        let buttons = [Button::South, Button::Guide, Button::Start];
        for (number, is_down) in joystick.buttons().iter().enumerate() {
            let expected = buttons.iter().any(|&button| button as usize == number);
            assert_eq!(*is_down, expected, "{number}");
        }
        assert_eq!(joystick.hats(), [hat::UP | hat::RIGHT]);
        let axes: Vec<_> = joystick.axes().collect();
        let places = [6, 7, 8, 9, 18, 19, 24, 23, 25, 22, 20, 21, 14, 16, 17, 15];
        assert_eq!(axes, places.map(from_byte));
        let acceleration = joystick.sensor_data(Sensor::Accelerometer).unwrap();
        assert_eq!(acceleration.map(f32::abs), [0.0, 0.0, GRAVITY]);
        assert!(acceleration[2] > 0.0);
        // Now the light shows player 2.
        let written = device.written.lock().unwrap();
        assert_eq!(written[0].len(), 49);
        assert_eq!(
            written[0][..12],
            [1, 1, 0xff, 0, 0xff, 0, 0, 0, 0, 0, 4, 0xff]
        );
    }

    #[test]
    fn other_reports() {
        let (joystick, _) = read(&[&[0, 0, 255, 0, 0x26, 0x04, 0]]);
        assert!(joystick.buttons()[Button::East as usize]);
        assert_eq!(joystick.hats(), [hat::LEFT]);
        let axes: Vec<_> = joystick.axes().take(6).collect();
        assert_eq!(axes, [32767, -32768, -32768, -32768, 32767, -32768]);
        let (joystick, _) = read(&[&[0xff; 49]]);
        assert!(!joystick.buttons().contains(&true));
        for len in 1..=64 {
            read(&[&vec![1; len]]);
        }
    }

    #[test]
    fn rumble() {
        let device = FakeDevice::default();
        let mut driver = start(&info(Bus::Bluetooth), &device).unwrap().driver;
        let report = driver.rumble(0x8000, 0x1200).unwrap();
        assert_eq!(report[..6], [1, 1, 0xff, 1, 0xff, 0x80]);
    }
}
