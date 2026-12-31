//! Hori's Wireless HORIPAD for Steam, translated from SDL's
//! `SDL_hidapi_steam_hori.c`. It can't rumble.

use std::io;
use std::time::Duration;

use super::{Driver, Start, hat_from_clock, send_buttons};
use crate::hid::{HidDevice, HidInfo, PACKET_LENGTH};
use crate::ids::*;
use crate::joystick::Joystick;
use crate::types::{Battery, Button, PowerState, Sensor};

const QUICK_ACCESS: usize = 11;
const RIGHT_PADDLE: usize = 12;
const LEFT_PADDLE: usize = 13;
const M1: usize = 14;
const M2: usize = 15;
const LEFT_STICK_TOUCH: usize = 16;
const RIGHT_STICK_TOUCH: usize = 17;
const BUTTON_COUNT: usize = 18;

/// Other reports are about new firmware.
const REPORT_USB: u8 = 0x07;
const REPORT_BLUETOOTH: u8 = 0x00;
const STATE_LENGTH: usize = 25;
/// Where the serial number is in the reports over USB.
const SERIAL: std::ops::Range<usize> = 38..44;
/// How long to wait for the report that has it.
const SERIAL_TIMEOUT: Duration = Duration::from_millis(16);
const GRAVITY: f32 = 9.80665;

pub(super) fn is_supported(info: &HidInfo) -> bool {
    info.vendor_id == VENDOR_HORI && matches!(info.product_id, HORI_STEAM | HORI_STEAM_BLUETOOTH)
}

struct Hori {
    is_wireless: bool,
    battery: u8,
    sensor_time: Duration,
}

pub(super) fn start(info: &HidInfo, device: &dyn HidDevice) -> Option<Start> {
    let is_wireless = info.product_id == HORI_STEAM_BLUETOOTH;
    let mut data = [0; PACKET_LENGTH];
    let serial = if !is_wireless
        && let Ok(size) = device.read(&mut data, SERIAL_TIMEOUT)
        && size >= SERIAL.end
        && data[0] == REPORT_USB
    {
        let parts = data[SERIAL].iter().map(|byte| format!("{byte:02x}"));
        Some(parts.collect::<Vec<_>>().join("-"))
    } else {
        None
    };
    Some(Start {
        driver: Box::new(Hori {
            is_wireless,
            battery: 0,
            sensor_time: Duration::ZERO,
        }),
        name: Some("Wireless HORIPAD For Steam"),
        serial,
        kind: None,
        ids: None,
        guid_type: 0,
        guid_version: None,
        mapping: None,
    })
}

impl Hori {
    /// Reports come at this rate. The controller's own clock has wrong values.
    fn sensor_interval(&self) -> Duration {
        Duration::from_micros(if self.is_wireless { 8333 } else { 4000 })
    }

    fn handle_state(&mut self, joystick: &mut Joystick, data: &[u8]) {
        const BUTTONS: [(usize, u8, usize); 18] = [
            (5, 0x10, Button::South as usize),
            (5, 0x20, Button::East as usize),
            (5, 0x40, QUICK_ACCESS),
            (5, 0x80, Button::West as usize),
            (6, 0x01, Button::North as usize),
            (6, 0x02, M1),
            (6, 0x04, Button::LeftShoulder as usize),
            (6, 0x08, Button::RightShoulder as usize),
            (6, 0x40, Button::Back as usize),
            (6, 0x80, Button::Start as usize),
            (7, 0x01, Button::Guide as usize),
            (7, 0x02, Button::LeftStick as usize),
            (7, 0x04, Button::RightStick as usize),
            (7, 0x08, M2),
            (7, 0x10, LEFT_STICK_TOUCH),
            (7, 0x20, RIGHT_STICK_TOUCH),
            (7, 0x40, RIGHT_PADDLE),
            (7, 0x80, LEFT_PADDLE),
        ];
        let scaled = |value: u8| (i32::from(value) * 257 - 32768) as i16;
        for (axis, &value) in data[1..5].iter().enumerate() {
            joystick.send_axis(axis, if value == 0x80 { 0 } else { scaled(value) });
        }
        joystick.send_hat(0, hat_from_clock(data[5] & 0x0f));
        send_buttons(joystick, data, &BUTTONS);
        joystick.send_axis(5, scaled(data[8]));
        joystick.send_axis(4, scaled(data[9]));

        self.sensor_time += self.sensor_interval();
        let value = |at: usize| f32::from(i16::from_le_bytes([data[at], data[at + 1]]));
        let gyroscope = [16, 12, 14].map(|at| -value(at) / 32768.0 * 2048f32.to_radians());
        joystick.send_sensor(Sensor::Gyroscope, self.sensor_time, gyroscope);
        let scale = GRAVITY * 8.0 / 32768.0;
        let acceleration = [value(22) * scale, -value(20) * scale, value(18) * scale];
        joystick.send_sensor(Sensor::Accelerometer, self.sensor_time, acceleration);

        if self.battery != data[24] {
            self.battery = data[24];
            let state = match (data[24] & 0x10 != 0, self.is_wireless) {
                (true, _) => PowerState::Charging,
                (false, true) => PowerState::Discharging,
                (false, false) => PowerState::Charged,
            };
            let percent = (data[24] & 0x0f).min(10) * 10;
            joystick.send_battery(Battery { state, percent });
        }
    }
}

impl Driver for Hori {
    fn joystick(&self) -> Joystick {
        let mut joystick = Joystick::new_gamepad(BUTTON_COUNT);
        let rate = if self.is_wireless { 120.0 } else { 250.0 };
        joystick.add_sensor(Sensor::Gyroscope, rate);
        joystick.add_sensor(Sensor::Accelerometer, rate);
        joystick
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
                STATE_LENGTH.. if matches!(data[0], REPORT_USB | REPORT_BLUETOOTH) => {
                    self.handle_state(joystick, &data);
                }
                _ => {}
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::hid::fake::FakeDevice;
    use crate::joystick::hat;

    #[test]
    fn state() {
        let info = HidInfo {
            vendor_id: VENDOR_HORI,
            product_id: HORI_STEAM,
            ..Default::default()
        };
        assert!(is_supported(&info));
        let mut report = [0; 64];
        report[..10].copy_from_slice(&[7, 0, 0x80, 255, 0x80, 0x26, 0x42, 0x89, 255, 0]);
        // A quarter of the range around X, and 1 g upwards.
        report[17] = 0xe0;
        report[21] = 0xf0;
        report[24] = 0x17;
        report[SERIAL].copy_from_slice(&[1, 2, 3, 4, 5, 0xab]);
        let device = FakeDevice::default();
        device.push(&report);
        let start = start(&info, &device).unwrap();
        assert_eq!(start.serial.as_deref(), Some("01-02-03-04-05-ab"));
        let mut driver = start.driver;
        let mut joystick = driver.joystick();
        for sensor in [Sensor::Gyroscope, Sensor::Accelerometer] {
            joystick.enable_sensor(sensor, true);
        }
        device.push(&report);
        device.push(&[0x23; 64]);
        let result = driver.update(&device, &mut joystick, Duration::ZERO);
        result.unwrap();
        let buttons = joystick.buttons().iter().enumerate();
        let pressed: Vec<_> = buttons.filter(|(_, down)| **down).map(|(n, _)| n).collect();
        let expected = [
            Button::East as usize,
            Button::Back as usize,
            Button::Guide as usize,
            LEFT_PADDLE,
            M1,
            M2,
        ];
        assert_eq!(pressed, expected);
        assert_eq!(joystick.hats(), [hat::LEFT]);
        let axes: Vec<_> = joystick.axes().collect();
        assert_eq!(axes, [-32768, 0, 32767, 0, -32768, 32767]);
        let [x, y, z] = joystick.sensor_data(Sensor::Gyroscope).unwrap();
        assert!((x - 512f32.to_radians()).abs() < 1e-3 && y == 0.0 && z == 0.0);
        let [_, y, _] = joystick.sensor_data(Sensor::Accelerometer).unwrap();
        assert!((y - GRAVITY).abs() < 1e-3);
        let battery = joystick.battery().unwrap();
        assert_eq!((battery.percent, battery.state), (70, PowerState::Charging));
    }
}
