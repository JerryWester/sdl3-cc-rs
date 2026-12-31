//! Amazon's Luna Controller, translated from SDL's `SDL_hidapi_luna.c`.

use std::io;
use std::time::Duration;

use super::{Driver, Start, hat_from_clock, remap, send_buttons};
use crate::hid::{HidDevice, HidInfo, PACKET_LENGTH};
use crate::ids::*;
use crate::joystick::Joystick;
use crate::types::{Battery, Button, PowerState};

const MICROPHONE: usize = 11;
const BUTTON_COUNT: usize = 12;

const REPORT_STATE: u8 = 0x01;
const REPORT_HOME: u8 = 0x02;
const REPORT_BATTERY: u8 = 0x04;
/// Reports without an id have this length. They come over USB.
const USB_LENGTH: usize = 10;

pub(super) fn is_supported(info: &HidInfo) -> bool {
    matches!(
        (info.vendor_id, info.product_id),
        (VENDOR_AMAZON | VENDOR_AMAZON_BLUETOOTH, LUNA_CONTROLLER)
    )
}

pub(super) fn start(_: &HidInfo, _: &dyn HidDevice) -> Option<Start> {
    Some(Start {
        driver: Box::new(Luna),
        name: Some("Amazon Luna Controller"),
        serial: None,
        kind: None,
        ids: None,
        guid_type: 0,
    })
}

struct Luna;

fn send_sticks(joystick: &mut Joystick, values: [u8; 4]) {
    for (axis, value) in values.into_iter().enumerate() {
        let value = match value {
            0x7f => 0,
            value => (i32::from(value) * 257 - 32768) as i16,
        };
        joystick.send_axis(axis, value);
    }
}

fn handle_usb(joystick: &mut Joystick, data: &[u8]) {
    const BUTTONS: [(usize, u8, usize); 12] = [
        (1, 0x01, Button::South as usize),
        (1, 0x02, Button::East as usize),
        (1, 0x04, Button::West as usize),
        (1, 0x08, Button::North as usize),
        (1, 0x10, Button::LeftShoulder as usize),
        (1, 0x20, Button::RightShoulder as usize),
        (1, 0x40, Button::Back as usize),
        (1, 0x80, Button::Start as usize),
        (2, 0x01, Button::Guide as usize),
        (2, 0x02, MICROPHONE),
        (2, 0x04, Button::LeftStick as usize),
        (2, 0x08, Button::RightStick as usize),
    ];
    send_buttons(joystick, data, &BUTTONS);
    joystick.send_hat(0, hat_from_clock(data[3] & 0x0f));
    send_sticks(joystick, [data[4], data[5], data[6], data[7]]);
    for (axis, value) in [(4, data[8]), (5, data[9])] {
        joystick.send_axis(axis, (i32::from(value) * 257 - 32768) as i16);
    }
}

fn handle_bluetooth(joystick: &mut Joystick, data: &[u8]) {
    const BUTTONS: [(usize, u8, usize); 11] = [
        (14, 0x01, Button::South as usize),
        (14, 0x02, Button::East as usize),
        (14, 0x08, Button::West as usize),
        (14, 0x10, Button::North as usize),
        (14, 0x40, Button::LeftShoulder as usize),
        (14, 0x80, Button::RightShoulder as usize),
        (15, 0x08, Button::Start as usize),
        (15, 0x20, Button::LeftStick as usize),
        (15, 0x40, Button::RightStick as usize),
        (16, 0x01, Button::Back as usize),
        (16, 0x02, MICROPHONE),
    ];
    match (data[0], data.len()) {
        (REPORT_HOME, 2..) => joystick.send_button(Button::Guide as usize, data[1] & 1 != 0),
        (REPORT_BATTERY, 2..) => joystick.send_battery(Battery {
            state: PowerState::Discharging,
            percent: (f32::from(data[1]) / 255.0 * 100.0).round() as u8,
        }),
        (REPORT_STATE, 17..) => {
            // From 1 to 8, and 0 in the center.
            joystick.send_hat(0, hat_from_clock((data[13] & 0x0f).wrapping_sub(1)));
            send_buttons(joystick, data, &BUTTONS);
            send_sticks(joystick, [data[2], data[4], data[6], data[8]]);
            for (axis, at) in [(4, 9), (5, 11)] {
                let value = u16::from_le_bytes([data[at], data[at + 1]]) & 0x3ff;
                let value = remap(value.into(), (0.0, 1023.0), (-32768.0, 32767.0));
                joystick.send_axis(axis, value as i16);
            }
        }
        _ => {}
    }
}

impl Driver for Luna {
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
                USB_LENGTH => handle_usb(joystick, &data),
                size => handle_bluetooth(joystick, &data[..size]),
            }
        }
    }

    /// SDL says so for USB too, where nothing happens, because both have the
    /// same product id.
    fn can_rumble(&self) -> bool {
        true
    }

    /// As for Xbox One controllers over Bluetooth, from 0 to 100.
    fn rumble(&mut self, low: u16, high: u16) -> Option<Vec<u8>> {
        let [low, high] = [low, high].map(|strength| (strength / 655) as u8);
        Some(vec![0x03, 0x0f, 0, 0, low, high, 0xff, 0, 0xeb])
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::hid::fake::FakeDevice;
    use crate::joystick::hat;

    fn update(reports: &[&[u8]]) -> Joystick {
        let device = FakeDevice::default();
        for report in reports {
            device.push(report);
        }
        let mut joystick = Luna.joystick();
        let result = Luna.update(&device, &mut joystick, Duration::ZERO);
        result.unwrap();
        joystick
    }

    fn pressed(joystick: &Joystick) -> Vec<usize> {
        let buttons = joystick.buttons().iter().enumerate();
        buttons
            .filter_map(|(number, &is_down)| is_down.then_some(number))
            .collect()
    }

    #[test]
    fn usb() {
        let joystick = update(&[&[0, 0x81, 0x0a, 0, 0, 255, 0x7f, 0x80, 0, 255]]);
        let expected = [
            Button::South as usize,
            Button::Start as usize,
            Button::RightStick as usize,
            MICROPHONE,
        ];
        assert_eq!(pressed(&joystick), expected);
        assert_eq!(joystick.hats(), [hat::UP]);
        let axes: Vec<_> = joystick.axes().collect();
        // The fourth one has moved so little that it is noise.
        assert_eq!(axes, [-32768, 32767, 0, 0, -32768, 32767]);
    }

    #[test]
    fn bluetooth() {
        let mut state = [0; 17];
        state[0] = REPORT_STATE;
        for at in [4, 6, 8] {
            state[at] = 0x7f;
        }
        state[11..13].copy_from_slice(&[0xff, 0x03]);
        state[13..].copy_from_slice(&[3, 0x10, 0x20, 0x02]);
        let joystick = update(&[&state, &[2, 1], &[4, 128]]);
        let expected = [
            Button::North as usize,
            Button::Guide as usize,
            Button::LeftStick as usize,
            MICROPHONE,
        ];
        assert_eq!(pressed(&joystick), expected);
        assert_eq!(joystick.hats(), [hat::RIGHT]);
        let axes: Vec<_> = joystick.axes().collect();
        assert_eq!(axes, [-32768, 0, 0, 0, -32768, 32767]);
        assert_eq!(joystick.battery().unwrap().percent, 50);
        assert_eq!(Luna.rumble(65535, 0).unwrap()[4..6], [100, 0]);
    }

    #[test]
    fn strange_reports_do_no_harm() {
        for id in 0..=255 {
            for len in 1..=64 {
                let mut report = vec![0xff; len];
                report[0] = id;
                update(&[&report]);
            }
        }
    }
}
