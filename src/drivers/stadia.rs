//! Google's Stadia Controller, translated from SDL's `SDL_hidapi_stadia.c`.

use std::io;
use std::time::Duration;

use super::{Driver, Start, hat_from_clock, remap, send_buttons};
use crate::hid::{HidDevice, HidInfo, PACKET_LENGTH};
use crate::ids::*;
use crate::joystick::Joystick;
use crate::types::Button;

const CAPTURE: usize = 11;
const ASSISTANT: usize = 12;
const BUTTON_COUNT: usize = 13;

const REPORT_STATE: u8 = 0x03;
const REPORT_RUMBLE: u8 = 0x05;

pub(super) fn is_supported(info: &HidInfo) -> bool {
    (info.vendor_id, info.product_id) == (VENDOR_GOOGLE, STADIA_CONTROLLER)
}

struct Stadia {
    can_rumble: bool,
}

pub(super) fn start(_: &HidInfo, device: &dyn HidDevice) -> Option<Start> {
    let can_rumble = device.write(&[REPORT_RUMBLE, 0, 0, 0, 0]).is_ok();
    Some(Start {
        driver: Box::new(Stadia { can_rumble }),
        name: Some("Google Stadia Controller"),
        serial: None,
        kind: None,
        ids: None,
        guid_type: 0,
        guid_version: None,
        mapping: None,
    })
}

/// New firmware sends one byte more, at the end.
fn handle_state(joystick: &mut Joystick, data: &[u8]) {
    const BUTTONS: [(usize, u8, usize); 13] = [
        (2, 0x01, CAPTURE),
        (2, 0x02, ASSISTANT),
        (2, 0x10, Button::Guide as usize),
        (2, 0x20, Button::Start as usize),
        (2, 0x40, Button::Back as usize),
        (2, 0x80, Button::RightStick as usize),
        (3, 0x01, Button::LeftStick as usize),
        (3, 0x02, Button::RightShoulder as usize),
        (3, 0x04, Button::LeftShoulder as usize),
        (3, 0x08, Button::North as usize),
        (3, 0x10, Button::West as usize),
        (3, 0x20, Button::East as usize),
        (3, 0x40, Button::South as usize),
    ];
    joystick.send_hat(0, hat_from_clock(data[1]));
    send_buttons(joystick, data, &BUTTONS);
    for (axis, &value) in data[4..8].iter().enumerate() {
        // The range is from 1 to 255.
        let value = match value {
            0x80 => 0,
            value => remap(value.into(), (1.0, 255.0), (-32768.0, 32767.0)) as i16,
        };
        joystick.send_axis(axis, value);
    }
    for (axis, value) in [(4, data[8]), (5, data[9])] {
        joystick.send_axis(axis, (i32::from(value) * 257 - 32768) as i16);
    }
}

impl Driver for Stadia {
    fn joystick(&self) -> Joystick {
        Joystick::new_gamepad(BUTTON_COUNT)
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
                10.. if data[0] == REPORT_STATE => handle_state(joystick, &data),
                _ => {}
            }
        }
    }

    fn can_rumble(&self) -> bool {
        self.can_rumble
    }

    fn rumble(&mut self, low: u16, high: u16) -> Option<Vec<u8>> {
        let ([a, b], [c, d]) = (low.to_le_bytes(), high.to_le_bytes());
        self.can_rumble.then(|| vec![REPORT_RUMBLE, a, b, c, d])
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::hid::fake::FakeDevice;
    use crate::joystick::hat;

    #[test]
    fn state_and_rumble() {
        let device = FakeDevice::default();
        let mut driver = start(&HidInfo::default(), &device).unwrap().driver;
        assert_eq!(*device.written.lock().unwrap(), [[5, 0, 0, 0, 0]]);
        let mut joystick = driver.joystick();
        device.push(&[3, 7, 0x12, 0x41, 1, 0x80, 255, 0, 0, 255, 0]);
        // Too short.
        device.push(&[3, 0, 0, 0, 0, 0, 0, 0, 0]);
        let result = driver.update(&device, &mut joystick, Duration::ZERO);
        result.unwrap();
        let buttons = joystick.buttons().iter().enumerate();
        let pressed: Vec<_> = buttons.filter(|(_, down)| **down).map(|(n, _)| n).collect();
        let expected = [
            Button::South as usize,
            Button::Guide as usize,
            Button::LeftStick as usize,
            ASSISTANT,
        ];
        assert_eq!(pressed, expected);
        assert_eq!(joystick.hats(), [hat::LEFT | hat::UP]);
        let axes: Vec<_> = joystick.axes().collect();
        assert_eq!(axes, [-32768, 0, 32767, -32768, -32768, 32767]);
        assert_eq!(
            driver.rumble(0x1234, 0xff).unwrap(),
            [5, 0x34, 0x12, 0xff, 0]
        );
    }
}
