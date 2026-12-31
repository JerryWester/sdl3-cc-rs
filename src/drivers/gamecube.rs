//! Adapters for GameCube controllers in their mode for PCs, translated from
//! SDL's `SDL_hidapi_gamecube.c`. Windows has one device for each slot.
//!
//! Nintendo's own adapter has all four controllers in one device, and needs
//! another driver on Windows. It is not here yet.

use std::io;
use std::time::Duration;

use super::{Driver, Start, remap, send_buttons};
use crate::hid::{HidDevice, HidInfo, PACKET_LENGTH};
use crate::ids::*;
use crate::joystick::Joystick;
use crate::types::GamepadKind;

/// The length of a report shows how old the firmware is. That before version 7
/// has the slot's number at the start, and can't rumble.
const OLD_LENGTH: usize = 10;
const NEW_LENGTH: usize = 9;

/// How long to wait for a report that shows whether rumble works.
const FIRST_REPORT_TIMEOUT: Duration = Duration::from_millis(16);

pub(super) fn is_supported(info: &HidInfo) -> bool {
    GAMECUBE_ADAPTERS.contains(&(info.vendor_id, info.product_id))
}

struct GameCube {
    /// The least and the greatest value that each axis has had.
    ranges: [(u8, u8); 6],
    can_rumble: bool,
}

pub(super) fn start(_: &HidInfo, device: &dyn HidDevice) -> Option<Start> {
    let mut data = [0; PACKET_LENGTH];
    let size = device.read(&mut data, FIRST_REPORT_TIMEOUT);
    // Triggers may have a higher value at rest.
    let (stick, trigger) = ((128 - 88, 128 + 88), (40, 128 + 88));
    Some(Start {
        driver: Box::new(GameCube {
            ranges: [stick, stick, stick, stick, trigger, trigger],
            can_rumble: size.is_ok_and(|size| size == NEW_LENGTH),
        }),
        name: Some("Nintendo GameCube Controller"),
        serial: None,
        kind: Some(GamepadKind::GameCube),
        ids: None,
        guid_type: 0,
        guid_version: None,
        mapping: None,
    })
}

impl GameCube {
    fn handle_state(&mut self, joystick: &mut Joystick, data: &[u8], is_old: bool) {
        const BUTTONS: [(usize, u8, usize); 12] = [
            (0, 0x02, 0),  // A
            (0, 0x04, 1),  // B
            (0, 0x01, 2),  // X
            (0, 0x08, 3),  // Y
            (1, 0x80, 4),  // Left
            (1, 0x20, 5),  // Right
            (1, 0x40, 6),  // Down
            (1, 0x10, 7),  // Up
            (1, 0x02, 8),  // Start
            (0, 0x80, 9),  // Z
            (0, 0x20, 10), // R, pressed all the way
            (0, 0x10, 11), // L, pressed all the way
        ];
        send_buttons(joystick, data, &BUTTONS);
        // The C stick is the other way around with old firmware.
        let axes = [
            (2, false),
            (3, true),
            (5, is_old),
            (4, !is_old),
            (6, false),
            (7, false),
        ];
        for (axis, (at, is_inverted)) in axes.into_iter().enumerate() {
            let value = if is_inverted { !data[at] } else { data[at] };
            let (min, max) = &mut self.ranges[axis];
            *min = value.min(*min);
            *max = value.max(*max);
            let from = (f32::from(*min), f32::from(*max));
            let value = remap(value.into(), from, (-32768.0, 32767.0));
            joystick.send_axis(axis, value as i16);
        }
    }
}

impl Driver for GameCube {
    fn joystick(&self) -> Joystick {
        Joystick::new_generic(6, 12, 0)
    }

    fn update(
        &mut self,
        device: &dyn HidDevice,
        joystick: &mut Joystick,
        _now: Duration,
    ) -> io::Result<()> {
        let mut data = [0; PACKET_LENGTH];
        loop {
            match device.read(&mut data, Duration::ZERO)? {
                0 => return Ok(()),
                OLD_LENGTH => self.handle_state(joystick, &data[1..], true),
                NEW_LENGTH => {
                    self.can_rumble = true;
                    self.handle_state(joystick, &data, false);
                }
                _ => {}
            }
        }
    }

    fn can_rumble(&self) -> bool {
        self.can_rumble
    }

    /// The motor is either on or off.
    fn rumble(&mut self, low: u16, high: u16) -> Option<Vec<u8>> {
        let strength = if low > 0 || high > 0 { 0xff } else { 0 };
        self.can_rumble.then(|| vec![0, strength, strength])
    }

    fn rumble_resend(&self) -> Duration {
        Duration::from_millis(16)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::hid::fake::FakeDevice;

    fn read(first: &[u8], second: &[u8]) -> (Box<dyn Driver>, Vec<usize>, Vec<i16>) {
        let (vendor_id, product_id) = GAMECUBE_ADAPTERS[0];
        let info = HidInfo {
            vendor_id,
            product_id,
            ..Default::default()
        };
        assert!(is_supported(&info));
        let device = FakeDevice::default();
        device.push(first);
        let mut driver = start(&info, &device).unwrap().driver;
        let mut joystick = driver.joystick();
        device.push(first);
        device.push(second);
        let result = driver.update(&device, &mut joystick, Duration::ZERO);
        result.unwrap();
        let buttons = joystick.buttons().iter().enumerate();
        let pressed = buttons.filter(|(_, down)| **down).map(|(n, _)| n).collect();
        (driver, pressed, joystick.axes().collect())
    }

    #[test]
    fn new_firmware() {
        let rest = [0, 0, 128, 127, 127, 128, 40, 40, 0];
        // A, Z and up, the left stick to the upper left, the C stick to the
        // lower right, L halfway.
        let state = [0x82, 0x10, 40, 39, 216, 216, 128, 40, 0];
        let (mut driver, pressed, axes) = read(&rest, &state);
        assert_eq!(pressed, [0, 7, 9]);
        assert_eq!(axes, [-32768, 32767, 32767, -32768, 0, -32768]);
        assert!(driver.can_rumble());
        assert_eq!(driver.rumble(1, 0).unwrap(), [0, 0xff, 0xff]);
        assert_eq!(driver.rumble(0, 0).unwrap(), [0, 0, 0]);
    }

    #[test]
    fn old_firmware() {
        let rest = [2, 0, 0, 128, 127, 128, 127, 40, 40, 0];
        let state = [2, 0x04, 0x02, 0, 127, 216, 39, 40, 216, 0];
        let (mut driver, pressed, axes) = read(&rest, &state);
        assert_eq!(pressed, [1, 8]);
        // The range grew to the left.
        assert_eq!(axes[0], -32768);
        assert_eq!(axes[2..], [32767, 32767, -32768, 32767]);
        assert!(!driver.can_rumble());
        assert_eq!(driver.rumble(1, 0), None);
    }
}
