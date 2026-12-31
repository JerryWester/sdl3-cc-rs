//! ZUIKI's MASCON PRO and EVOTOP controllers, translated from SDL's
//! `SDL_hidapi_zuiki.c`.

use std::collections::VecDeque;
use std::io;
use std::time::Duration;

use super::{Driver, Start, hat_from_clock, read_i16, remap, send_buttons, send_sticks};
use crate::hid::{HidDevice, HidInfo, PACKET_LENGTH};
use crate::ids::*;
use crate::joystick::Joystick;
use crate::types::{Button, Sensor};

const BUTTON_COUNT: usize = 11;
const GRAVITY: f32 = 9.80665;
/// Of how many values of the gyroscope the middle one counts.
const FILTER_LENGTH: usize = 11;

/// Where a report has the sensors' values.
const SENSORS: usize = 8;
const SENSORS_BLUETOOTH: usize = 17;
const SENSORS_LENGTH: usize = 12;

pub(super) fn is_supported(info: &HidInfo) -> bool {
    info.vendor_id == VENDOR_ZUIKI
        && matches!(
            info.product_id,
            ZUIKI_MASCON_PRO
                | ZUIKI_EVOTOP_BT
                | ZUIKI_EVOTOP_UWB
                | ZUIKI_EVOTOP
                | ZUIKI_EVOTOP_AXIS
        )
}

struct Zuiki {
    product_id: u16,
    sensor_rate: Option<f32>,
    /// The last values of the gyroscope's axes.
    filters: [VecDeque<f32>; 3],
}

pub(super) fn start(info: &HidInfo, device: &dyn HidDevice) -> Option<Start> {
    let mut data = [0; PACKET_LENGTH];
    let has_report = (0..10).any(|_| {
        let size = device.read(&mut data, Duration::from_millis(10));
        size.is_ok_and(|size| size > 0)
    });
    if !has_report {
        return None;
    }
    let (name, sensor_rate) = match info.product_id {
        ZUIKI_MASCON_PRO => (Some("ZUIKI MASCON PRO"), None),
        ZUIKI_EVOTOP => (None, Some(200.0)),
        ZUIKI_EVOTOP_UWB => (None, Some(100.0)),
        ZUIKI_EVOTOP_BT => (Some("ZUIKI EVOTOP"), (data[16] != 0).then_some(50.0)),
        _ => (Some("ZUIKI EVOTOP AXIS"), None),
    };
    Some(Start {
        driver: Box::new(Zuiki {
            product_id: info.product_id,
            sensor_rate,
            filters: Default::default(),
        }),
        name,
        serial: None,
        kind: None,
        ids: None,
        guid_type: 0,
        guid_version: None,
        mapping: None,
    })
}

/// Adds a value and gives the middle one of the last few.
fn median(filter: &mut VecDeque<f32>, value: f32) -> f32 {
    if filter.len() == FILTER_LENGTH {
        filter.pop_front();
    }
    filter.push_back(value);
    let mut sorted: Vec<_> = filter.iter().copied().collect();
    sorted.sort_by(f32::total_cmp);
    sorted[sorted.len() / 2]
}

impl Zuiki {
    fn handle_sensors(&mut self, joystick: &mut Joystick, data: &[u8], now: Duration) {
        if self.sensor_rate.is_none() || data.len() < SENSORS_LENGTH {
            return;
        }
        let axes = |at| {
            let [x, z, y] = [at, at + 2, at + 4].map(|at| f32::from(read_i16(data, at)));
            [x, y, -z]
        };
        let scale = 1024f32.to_radians() / 32768.0;
        let mut gyroscope = axes(0).map(|value| value * scale);
        for (value, filter) in gyroscope.iter_mut().zip(&mut self.filters) {
            *value = median(filter, *value);
        }
        joystick.send_sensor(Sensor::Gyroscope, now, gyroscope);
        let acceleration = axes(6).map(|value| value * (8.0 / 32768.0 * GRAVITY));
        joystick.send_sensor(Sensor::Accelerometer, now, acceleration);
    }

    /// The share button, 0x20 in the second byte, is left out as in SDL.
    fn handle_state(&mut self, joystick: &mut Joystick, data: &[u8], now: Duration) {
        const BUTTONS: [(usize, u8, usize); 11] = [
            (0, 0x01, Button::North as usize),
            (0, 0x02, Button::East as usize),
            (0, 0x04, Button::South as usize),
            (0, 0x08, Button::West as usize),
            (0, 0x10, Button::LeftShoulder as usize),
            (0, 0x20, Button::RightShoulder as usize),
            (1, 0x01, Button::Back as usize),
            (1, 0x02, Button::Start as usize),
            (1, 0x04, Button::LeftStick as usize),
            (1, 0x08, Button::RightStick as usize),
            (1, 0x10, Button::Guide as usize),
        ];
        if data.len() < 7 {
            return;
        }
        joystick.send_hat(0, hat_from_clock(data[2]));
        send_buttons(joystick, data, &BUTTONS);
        for (axis, mask) in [(4, 0x40), (5, 0x80)] {
            let is_down = data[0] & mask != 0;
            joystick.send_axis(axis, if is_down { i16::MAX } else { i16::MIN });
        }
        send_sticks(joystick, [data[3], data[4], data[5], data[6]]);
        self.handle_sensors(joystick, data.get(SENSORS..).unwrap_or(&[]), now);
    }

    fn handle_bluetooth(&mut self, joystick: &mut Joystick, data: &[u8], now: Duration) {
        const BUTTONS: [(usize, u8, usize); 11] = [
            (14, 0x01, Button::South as usize),
            (14, 0x02, Button::East as usize),
            (14, 0x08, Button::West as usize),
            (14, 0x10, Button::North as usize),
            (14, 0x40, Button::LeftShoulder as usize),
            (14, 0x80, Button::RightShoulder as usize),
            (15, 0x04, Button::Back as usize),
            (15, 0x08, Button::Start as usize),
            (15, 0x10, Button::Guide as usize),
            (15, 0x20, Button::LeftStick as usize),
            (15, 0x40, Button::RightStick as usize),
        ];
        if data.len() < 16 {
            return;
        }
        for axis in 0..6 {
            let value = u16::from_le_bytes([data[1 + axis * 2], data[2 + axis * 2]]);
            let max = if axis < 4 { 65535.0 } else { 1023.0 };
            let value = remap(value.into(), (0.0, max), (-32768.0, 32767.0));
            joystick.send_axis(axis, value as i16);
        }
        // From 1 to 8, and 0 in the center.
        joystick.send_hat(0, hat_from_clock(data[13].wrapping_sub(1)));
        send_buttons(joystick, data, &BUTTONS);
        self.handle_sensors(joystick, data.get(SENSORS_BLUETOOTH..).unwrap_or(&[]), now);
    }
}

impl Driver for Zuiki {
    fn joystick(&self) -> Joystick {
        let mut joystick = Joystick::new_gamepad(BUTTON_COUNT);
        if let Some(rate) = self.sensor_rate {
            joystick.add_sensor(Sensor::Gyroscope, rate);
            joystick.add_sensor(Sensor::Accelerometer, rate);
        }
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
                size if self.product_id == ZUIKI_EVOTOP_BT => {
                    self.handle_bluetooth(joystick, &data[..size], now);
                }
                size => self.handle_state(joystick, &data[..size], now),
            }
        }
    }

    /// The data is a whole report.
    fn send_effect(&mut self, device: &dyn HidDevice, data: &[u8]) -> io::Result<()> {
        device.write(data)
    }

    fn can_rumble(&self) -> bool {
        self.product_id != ZUIKI_EVOTOP_AXIS
    }

    fn rumble(&mut self, low: u16, high: u16) -> Option<Vec<u8>> {
        let [low, high] = [low, high].map(|strength| (strength >> 8) as u8);
        self.can_rumble().then(|| vec![0, 0, 0, 0, low, high, 0, 0])
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::hid::fake::FakeDevice;
    use crate::joystick::hat;

    fn read(product_id: u16, report: &[u8]) -> (Box<dyn Driver>, Joystick) {
        let info = HidInfo {
            vendor_id: VENDOR_ZUIKI,
            product_id,
            ..Default::default()
        };
        assert!(is_supported(&info));
        let device = FakeDevice::default();
        assert!(start(&info, &device).is_none());
        device.push(report);
        let mut driver = start(&info, &device).unwrap().driver;
        let mut joystick = driver.joystick();
        for sensor in [Sensor::Gyroscope, Sensor::Accelerometer] {
            joystick.enable_sensor(sensor, true);
        }
        device.push(report);
        for length in 1..=report.len() {
            device.push(&report[..length]);
        }
        let result = driver.update(&device, &mut joystick, Duration::ZERO);
        result.unwrap();
        (driver, joystick)
    }

    fn pressed(joystick: &Joystick) -> Vec<usize> {
        let buttons = joystick.buttons().iter().enumerate();
        buttons.filter(|(_, down)| **down).map(|(n, _)| n).collect()
    }

    /// A quarter of the range around X, 1 g upwards.
    const MOTION: [u8; 12] = [0, 0x20, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0x10];

    fn check_motion(joystick: &Joystick) {
        let [x, y, z] = joystick.sensor_data(Sensor::Gyroscope).unwrap();
        assert!((x - 256f32.to_radians()).abs() < 1e-3 && y == 0.0 && z == 0.0);
        let [x, y, z] = joystick.sensor_data(Sensor::Accelerometer).unwrap();
        assert!((y - GRAVITY).abs() < 1e-3 && x == 0.0 && z == 0.0);
    }

    #[test]
    fn evotop() {
        let mut report = vec![0x84, 0x12, 6, 0, 0x7f, 255, 0x7f, 0];
        report.extend(MOTION);
        let (mut driver, joystick) = read(ZUIKI_EVOTOP, &report);
        let expected = [
            Button::South as usize,
            Button::Guide as usize,
            Button::Start as usize,
        ];
        assert_eq!(pressed(&joystick), expected);
        assert_eq!(joystick.hats(), [hat::LEFT]);
        let axes: Vec<_> = joystick.axes().collect();
        assert_eq!(axes, [-32768, 0, 32767, 0, -32768, 32767]);
        check_motion(&joystick);
        let rumble = driver.rumble(0xffff, 0x8000).unwrap();
        assert_eq!(rumble, [0, 0, 0, 0, 0xff, 0x80, 0, 0]);

        let (driver, joystick) = read(ZUIKI_EVOTOP_AXIS, &report);
        assert!(!driver.can_rumble());
        assert_eq!(joystick.sensor_rate(Sensor::Gyroscope), None);
    }

    #[test]
    fn evotop_over_bluetooth() {
        let mut report = vec![1, 0, 0, 0xff, 0xff, 0, 0x80, 0, 0x80, 0xff, 3, 0, 0];
        report.extend([8, 0x42, 0x04, 1]);
        report.extend(MOTION);
        let (_, joystick) = read(ZUIKI_EVOTOP_BT, &report);
        let expected = [
            Button::East as usize,
            Button::Back as usize,
            Button::LeftShoulder as usize,
        ];
        assert_eq!(pressed(&joystick), expected);
        assert_eq!(joystick.hats(), [hat::UP | hat::LEFT]);
        let axes: Vec<_> = joystick.axes().collect();
        assert_eq!(axes, [-32768, 32767, 0, 0, 32767, -32768]);
        check_motion(&joystick);

        report[16] = 0;
        let (_, joystick) = read(ZUIKI_EVOTOP_BT, &report);
        assert_eq!(joystick.sensor_rate(Sensor::Gyroscope), None);
    }

    #[test]
    fn single_wrong_values_are_left_out() {
        let mut filter = VecDeque::new();
        for _ in 0..20 {
            assert_eq!(median(&mut filter, 1.0), 1.0);
        }
        assert_eq!(median(&mut filter, 99.0), 1.0);
        assert_eq!(filter.len(), FILTER_LENGTH);
    }
}
