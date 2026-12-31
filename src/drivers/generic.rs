//! Controllers of any other kind, which Windows reads with DirectInput and
//! macOS with IOKit. From SDL's `SDL_dinputjoystick.c`.
//!
//! Neither of them has reports for this. `hid::directinput` and `hid::macos`
//! make some, so that these controllers can be treated as all others. Each report is one change: what
//! kind of part it is, its number, and the new value as an `u16`.

use std::io;
use std::time::Duration;

use super::{Driver, Start, hat_from_clock};
use crate::hid::{HidDevice, HidInfo};
use crate::joystick::{Joystick, hat};

pub(crate) const REPORT_LENGTH: usize = 4;

pub(crate) const PART_AXIS: u8 = 0;
pub(crate) const PART_BUTTON: u8 = 1;
/// The value is the direction in hundredths of a degree, clockwise from the
/// top, or 0xffff.
pub(crate) const PART_HAT: u8 = 2;

/// A made-up feature report. After the id it has the number of axes, buttons
/// and hats, and whether there is rumble.
pub(crate) const FEATURE_PARTS: u8 = 0;
pub(crate) const FEATURE_LENGTH: usize = 5;

struct Generic {
    axes: usize,
    buttons: usize,
    hats: usize,
    has_rumble: bool,
}

pub(super) fn start(info: &HidInfo, device: &dyn HidDevice) -> Option<Start> {
    let mut parts = [0; FEATURE_LENGTH];
    parts[0] = FEATURE_PARTS;
    if let Err(err) = device.feature_report(&mut parts) {
        log::warn!("could not ask for the parts of {info:?}: {err}");
    }
    let [_, axes, buttons, hats, rumble] = parts;
    Some(Start {
        driver: Box::new(Generic {
            axes: axes.into(),
            buttons: buttons.into(),
            hats: hats.into(),
            has_rumble: rumble != 0,
        }),
        name: None,
        serial: None,
        kind: None,
        ids: None,
        guid_type: 0,
        guid_version: None,
        mapping: None,
    })
}

impl Driver for Generic {
    fn joystick(&self) -> Joystick {
        Joystick::new_generic(self.axes, self.buttons, self.hats)
    }

    fn update(
        &mut self,
        device: &dyn HidDevice,
        joystick: &mut Joystick,
        _: Duration,
    ) -> io::Result<()> {
        let mut report = [0; REPORT_LENGTH];
        while device.read(&mut report, Duration::ZERO)? == REPORT_LENGTH {
            let [part, index, low, high] = report;
            let index = usize::from(index);
            let value = u16::from_le_bytes([low, high]);
            match part {
                PART_AXIS => joystick.send_axis(index, value as i16),
                PART_BUTTON => joystick.send_button(index, value != 0),
                PART_HAT => joystick.send_hat(index, hat_from_angle(value)),
                _ => {}
            }
        }
        Ok(())
    }

    fn can_rumble(&self) -> bool {
        self.has_rumble
    }

    /// The number 0 and the strengths.
    fn rumble(&mut self, low: u16, high: u16) -> Option<Vec<u8>> {
        let ([a, b], [c, d]) = (low.to_le_bytes(), high.to_le_bytes());
        self.has_rumble.then(|| vec![0, a, b, c, d])
    }
}

/// `TranslatePOV`.
fn hat_from_angle(angle: u16) -> u8 {
    if angle == 0xffff {
        return hat::CENTERED;
    }
    let eighths = (u32::from(angle) + 4500 / 2) % 36000 / 4500;
    hat_from_clock(eighths as u8)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn angles_become_directions() {
        assert_eq!(hat_from_angle(0xffff), hat::CENTERED);
        assert_eq!(hat_from_angle(0), hat::UP);
        assert_eq!(hat_from_angle(35000), hat::UP);
        assert_eq!(hat_from_angle(13500), hat::DOWN | hat::RIGHT);
        assert_eq!(hat_from_angle(27000), hat::LEFT);
    }
}
