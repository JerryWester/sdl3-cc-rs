//! Controllers that Windows reads with XInput, translated from SDL's
//! `SDL_xinputjoystick.c`.
//!
//! XInput has no reports. `hid::xinput` makes some, so that these controllers
//! can be treated as all others. A report is an `XINPUT_GAMEPAD`, followed by
//! the type and the level of the battery.

use std::io;
use std::time::Duration;

use super::{Driver, Start};
use crate::hid::{HidDevice, HidInfo};
use crate::joystick::{Joystick, hat};
use crate::types::{Battery, PowerState};

pub(crate) const REPORT_LENGTH: usize = 14;

/// The bits of the joystick's buttons, in their order: A, B, X, Y, the
/// shoulders, Back, Start, the sticks and Guide.
const BUTTONS: [u16; 11] = [
    0x1000, 0x2000, 0x4000, 0x8000, 0x0100, 0x0200, 0x0020, 0x0010, 0x0040, 0x0080, 0x0400,
];

const HATS: [(u16, u8); 4] = [
    (0x0001, hat::UP),
    (0x0002, hat::DOWN),
    (0x0004, hat::LEFT),
    (0x0008, hat::RIGHT),
];

const BATTERY_DISCONNECTED: u8 = 0;
const BATTERY_WIRED: u8 = 1;
const BATTERY_UNKNOWN: u8 = 0xff;

struct XInputDriver;

pub(super) fn start(_: &HidInfo, _: &dyn HidDevice) -> Option<Start> {
    Some(Start {
        driver: Box::new(XInputDriver),
        name: None,
        serial: None,
        kind: None,
        ids: None,
        guid_type: 0,
        guid_version: None,
        mapping: None,
    })
}

impl Driver for XInputDriver {
    fn joystick(&self) -> Joystick {
        Joystick::with_rest(&[0, 0, i16::MIN, 0, 0, i16::MIN], BUTTONS.len())
    }

    fn update(
        &mut self,
        device: &dyn HidDevice,
        joystick: &mut Joystick,
        _: Duration,
    ) -> io::Result<()> {
        let mut report = [0; REPORT_LENGTH];
        while device.read(&mut report, Duration::ZERO)? == REPORT_LENGTH {
            handle_report(joystick, &report);
        }
        Ok(())
    }

    fn can_rumble(&self) -> bool {
        true
    }

    /// The number 0 and an `XINPUT_VIBRATION`.
    fn rumble(&mut self, low: u16, high: u16) -> Option<Vec<u8>> {
        let ([a, b], [c, d]) = (low.to_le_bytes(), high.to_le_bytes());
        Some(vec![0, a, b, c, d])
    }
}

/// `UpdateXInputJoystickState`.
fn handle_report(joystick: &mut Joystick, report: &[u8; REPORT_LENGTH]) {
    let stick = |byte: usize| i16::from_le_bytes([report[byte], report[byte + 1]]);
    let trigger = |byte: usize| (i32::from(report[byte]) * 257 - 32768) as i16;
    joystick.send_axis(0, stick(4));
    joystick.send_axis(1, !stick(6));
    joystick.send_axis(2, trigger(2));
    joystick.send_axis(3, stick(8));
    joystick.send_axis(4, !stick(10));
    joystick.send_axis(5, trigger(3));

    let pressed = u16::from_le_bytes([report[0], report[1]]);
    for (button, mask) in BUTTONS.into_iter().enumerate() {
        joystick.send_button(button, pressed & mask != 0);
    }
    let directions = HATS.iter().filter(|(mask, _)| pressed & mask != 0);
    joystick.send_hat(0, directions.fold(hat::CENTERED, |hat, (_, bit)| hat | bit));

    let state = match report[12] {
        BATTERY_DISCONNECTED | BATTERY_UNKNOWN => return,
        BATTERY_WIRED => PowerState::Charging,
        _ => PowerState::Discharging,
    };
    let percent = match report[13] {
        0 => 10,
        1 => 40,
        2 => 70,
        _ => 100,
    };
    joystick.send_battery(Battery { state, percent });
}
