//! Other companies' controllers for the PlayStation 3, translated from the part
//! for them in SDL's `SDL_hidapi_ps3.c`.
//!
//! Sony's own are left to Windows, as in SDL. They need a driver there.

use std::io;
use std::time::Duration;

use super::{Driver, Start, hat_from_clock};
use crate::hid::{HidDevice, HidInfo, PACKET_LENGTH};
use crate::ids::*;
use crate::joystick::{Joystick, hat};
use crate::types::{Axis, Button, GamepadKind, Sensor};

const GRAVITY: f32 = 9.80665;

/// Buttons in the first two bytes of all reports.
const BUTTONS: [(usize, u8, Button); 11] = [
    (0, 0x01, Button::West),
    (0, 0x02, Button::South),
    (0, 0x04, Button::East),
    (0, 0x08, Button::North),
    (0, 0x10, Button::LeftShoulder),
    (0, 0x20, Button::RightShoulder),
    (1, 0x01, Button::Back),
    (1, 0x02, Button::Start),
    (1, 0x04, Button::LeftStick),
    (1, 0x08, Button::RightStick),
    (1, 0x10, Button::Guide),
];

/// Where the report has how hard south, east, west, north, both shoulder
/// buttons, and up, down, left and right of the pad are pressed.
const PRESSURE: [usize; 10] = [13, 12, 14, 11, 15, 16, 9, 10, 8, 7];

pub(super) fn is_supported(info: &HidInfo) -> bool {
    info.vendor_id != VENDOR_SONY
        && (is_chillstream(info)
            || match super::known_kind(info) {
                Some(kind) => kind == GamepadKind::Ps3,
                None => super::can_ask_for_playstation(info),
            })
}

fn is_chillstream(info: &HidInfo) -> bool {
    (info.vendor_id, info.product_id) == LOGITECH_CHILLSTREAM
}

/// Whether the controller says that it is one.
fn is_ps3(device: &dyn HidDevice) -> bool {
    [(0x03, 8), (0x00, 9)].into_iter().any(|(id, len)| {
        let mut data = [0; PACKET_LENGTH];
        data[0] = id;
        let size = device.feature_report(&mut data);
        size.is_ok_and(|size| size == len) && data[2] == 0x26
    })
}

struct Ps3 {
    has_pressure: bool,
    /// The Cyborg V3 has the pad only as pressure.
    is_cyborg: bool,
}

pub(super) fn start(info: &HidInfo, device: &dyn HidDevice) -> Option<Start> {
    if !is_chillstream(info) && !is_ps3(device) {
        return None;
    }
    let ids = (info.vendor_id, info.product_id);
    Some(Start {
        driver: Box::new(Ps3 {
            has_pressure: ids != SWITCH_RETRO_CONTROLLER,
            is_cyborg: ids == SAITEK_CYBORG_V3,
        }),
        name: is_chillstream(info).then_some("Logitech ChillStream"),
        serial: None,
        kind: Some(GamepadKind::Ps3),
        ids: None,
        guid_type: 0,
        guid_version: None,
        mapping: None,
    })
}

fn axis(value: u8) -> i16 {
    (i32::from(value) * 257 - 32768) as i16
}

impl Ps3 {
    /// Both kinds of reports are the same from the sticks on, but the shorter
    /// one has the pad and the buttons together in one byte less.
    fn handle_report(&self, joystick: &mut Joystick, data: &[u8], now: Duration) {
        let is_short = data.len() == 18;
        for (byte, mask, button) in BUTTONS {
            // The pad is there in short reports.
            if !(is_short && button == Button::Guide) {
                joystick.send_button(button as usize, data[byte] & mask != 0);
            }
        }
        let direction = if is_short {
            hat_from_clock(data[1] >> 4)
        } else if self.is_cyborg {
            let pads = [hat::RIGHT, hat::LEFT, hat::UP, hat::DOWN];
            let pressed = pads.into_iter().zip(&data[7..]);
            let pressed = pressed.filter(|(_, value)| **value != 0);
            pressed.fold(hat::CENTERED, |hat, (bit, _)| hat | bit)
        } else {
            hat_from_clock(data[2] & 0x0f)
        };
        joystick.send_hat(0, direction);

        // Now the same positions fit both.
        let after_pad = &data[if is_short { 2 } else { 3 }..];
        let at = |position: usize| after_pad[position - 3];
        let triggers = [
            (Axis::LeftTrigger, 17, 0x40),
            (Axis::RightTrigger, 18, 0x80),
        ];
        for (name, position, mask) in triggers {
            let is_down = !is_short && data[0] & mask != 0;
            let value = if is_down { 0xff } else { at(position) };
            joystick.send_axis(name as usize, axis(value));
        }
        let sticks = [Axis::LeftX, Axis::LeftY, Axis::RightX, Axis::RightY];
        for (position, name) in sticks.into_iter().enumerate() {
            joystick.send_axis(name as usize, axis(at(3 + position)));
        }
        if self.has_pressure {
            for (number, position) in PRESSURE.into_iter().enumerate() {
                joystick.send_axis(6 + number, axis(at(position)));
            }
        }
        if data.len() >= 25 && joystick.has_enabled_sensor() {
            let acceleration = [19, 21, 23].map(|at| {
                let value = i16::from_le_bytes([data[at], data[at + 1]]);
                (512.0 - f32::from(value)) / 113.0 * GRAVITY
            });
            joystick.send_sensor(Sensor::Accelerometer, now, acceleration);
        }
    }
}

impl Driver for Ps3 {
    fn joystick(&self) -> Joystick {
        let mut joystick = Joystick::new_gamepad(11);
        if self.has_pressure {
            joystick.add_axes_at_min(PRESSURE.len());
        }
        joystick.add_sensor(Sensor::Accelerometer, 100.0);
        joystick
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
                size @ 18.. => self.handle_report(joystick, &data[..size], now),
                _ => {}
            }
        }
    }

    fn rumble(&mut self, _: u16, _: u16) -> Option<Vec<u8>> {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::hid::fake::FakeDevice;

    fn info((vendor_id, product_id): (u16, u16)) -> HidInfo {
        HidInfo {
            vendor_id,
            product_id,
            ..Default::default()
        }
    }

    /// The state after a report with these changes.
    fn read(ids: (u16, u16), len: usize, changes: &[(usize, u8)]) -> Joystick {
        let device = FakeDevice::default();
        device.set_feature(&[3, 0, 0x26, 0, 0, 0, 0, 0]);
        let mut driver = start(&info(ids), &device).unwrap().driver;
        let mut joystick = driver.joystick();
        joystick.enable_sensor(Sensor::Accelerometer, true);
        let mut report = vec![0; len];
        for &(at, value) in changes {
            report[at] = value;
        }
        device.push(&report);
        driver
            .update(&device, &mut joystick, Duration::ZERO)
            .unwrap();
        joystick
    }

    const PAD: (u16, u16) = (0x0f0d, 0xfffe);

    #[test]
    fn only_those_that_say_so() {
        let device = FakeDevice::default();
        assert!(is_supported(&info(PAD)));
        assert!(start(&info(PAD), &device).is_none());
        assert!(start(&info(LOGITECH_CHILLSTREAM), &device).is_some());
        // A DualShock 3.
        assert!(!is_supported(&info((VENDOR_SONY, 0x0268))));
    }

    #[test]
    fn long_reports() {
        for (byte, mask, button) in BUTTONS {
            let joystick = read(PAD, 27, &[(byte, mask)]);
            assert_eq!(joystick.buttons().iter().filter(|down| **down).count(), 1);
            assert!(joystick.buttons()[button as usize]);
        }
        let sticks = [(3, 1), (4, 2), (5, 3), (6, 4)];
        let pressure = [(7, 7), (8, 8), (9, 9), (10, 10), (11, 11), (12, 12)];
        let more = [(13, 13), (14, 14), (15, 15), (16, 16), (18, 200)];
        // The left trigger is only a bit. Flat on a table, Z has 113 less.
        let others = [(0, 0x40), (2, 3), (19, 0), (20, 2), (22, 2)];
        let z = (512u16 - 113).to_le_bytes();
        let z = [(23, z[0]), (24, z[1])];
        let changes = [&sticks[..], &pressure, &more, &others, &z].concat();
        let joystick = read(PAD, 27, &changes);
        assert_eq!(joystick.hats(), [hat::RIGHT | hat::DOWN]);
        let axes: Vec<_> = joystick.axes().collect();
        assert_eq!(axes[..4], [1, 2, 3, 4].map(axis));
        assert_eq!(axes[4..6], [32767, axis(200)]);
        assert_eq!(axes[6..], [13, 12, 14, 11, 15, 16, 9, 10, 8, 7].map(axis));
        let acceleration = joystick.sensor_data(Sensor::Accelerometer);
        assert_eq!(acceleration, Some([0.0, 0.0, GRAVITY]));
    }

    #[test]
    fn short_reports() {
        // SDL's offsets for these, with the value of the axis that they are.
        let changes = [
            (1, 0x68),
            (2, 101),
            (5, 104),
            (16, 105),
            (17, 106),
            (12, 107),
            (10, 110),
            (15, 112),
            (6, 116),
        ];
        let joystick = read(PAD, 18, &changes);
        assert!(joystick.buttons()[Button::RightStick as usize]);
        assert!(!joystick.buttons()[Button::Guide as usize]);
        assert_eq!(joystick.hats(), [hat::LEFT]);
        let axes: Vec<_> = joystick.axes().collect();
        for (at, value) in [
            (0, 101),
            (3, 104),
            (4, 105),
            (5, 106),
            (6, 107),
            (9, 110),
            (11, 112),
            (15, 116),
        ] {
            assert_eq!(axes[at], axis(value), "axis {at}");
        }
    }

    #[test]
    fn special_ones() {
        let joystick = read(SAITEK_CYBORG_V3, 27, &[(8, 1), (9, 1)]);
        assert_eq!(joystick.hats(), [hat::LEFT | hat::UP]);
        let joystick = read(SWITCH_RETRO_CONTROLLER, 27, &[]);
        assert_eq!(joystick.axes().len(), 6);
        for len in 1..=64 {
            read(PAD, len, &[]);
        }
    }
}
