//! 8BitDo controllers, translated from SDL's `SDL_hidapi_8bitdo.c`.

use std::io;
use std::thread;
use std::time::Duration;

use super::{Driver, Start, hat_from_clock, remap};
use crate::hid::{Bus, HidDevice, HidInfo, PACKET_LENGTH};
use crate::ids::*;
use crate::joystick::Joystick;
use crate::types::{Axis, Battery, Button, PowerState, Sensor};

// The numbers of the joystick buttons that not all controllers have. Those
// before are in the order of `Button`.
const L4: usize = 11;
const R4: usize = 12;
const PL: usize = 13;
const PR: usize = 14;
const SHARE: usize = 15;

const FEATURE_ULTIMATE_3: u8 = 0x30;
/// Reading this report turns on the reports with everything in them.
const FEATURE_ENABLE_ENHANCED: u8 = 0x06;

const REPORT_ENHANCED_BLUETOOTH: u8 = 0x01;
const REPORT_PLAIN: u8 = 0x03;
const REPORT_ENHANCED: u8 = 0x04;

const HAS_SENSOR_TIME: u8 = 0xaa;

const GRAVITY: f32 = 9.80665;
const ACCELERATION_SCALE: f32 = GRAVITY / 4096.0;
const MAX_DEGREES_PER_SECOND: f32 = 2000.0;

pub(super) fn is_supported(info: &HidInfo) -> bool {
    info.vendor_id == VENDOR_8BITDO
        && matches!(
            info.product_id,
            SF30_PRO
                | SF30_PRO_BT
                | SN30_PRO
                | SN30_PRO_BT
                | PRO_2
                | PRO_2_BT
                | PRO_3
                | ULTIMATE_2_BT
                | ULTIMATE_2_WIRELESS
                | ULTIMATE_2C_WIRED
                | ULTIMATE_2C_WIRELESS
                | ULTIMATE_2C_WIRELESS_2_4G
                | ULTIMATE_3
        )
}

#[derive(Default)]
struct EightBitDo {
    product_id: u16,
    has_sensors: bool,
    has_rumble: bool,
    has_trigger_rumble: bool,
    has_battery: bool,
    /// Whether the reports have the time at which the sensors were read.
    has_sensor_time: bool,
    /// How often the sensors are read in a second.
    sensor_rate: u32,
    sensor_time: Duration,
    sensor_interval: Duration,
    /// The controller's clock in microseconds, 0 before the first report.
    last_tick: u32,
    rumble: [u8; 2],
    trigger_rumble: [u8; 2],
}

/// Finds out what the controller can do. `HIDAPI_Driver8BitDo_InitDevice`.
pub(super) fn start(info: &HidInfo, device: &dyn HidDevice) -> Option<Start> {
    const ATTEMPTS: usize = 5;

    let mut driver = EightBitDo {
        product_id: info.product_id,
        ..Default::default()
    };
    let mut serial = None;
    let mut data = [0; PACKET_LENGTH];
    match info.product_id {
        ULTIMATE_2_WIRELESS | ULTIMATE_2_BT => {
            // Firmware 1.02 has reports of 12 bytes, 1.03 of 34 bytes. Over
            // Bluetooth the first one can take 250 ms.
            const LONG_REPORT: usize = 34;
            for _ in 0..ATTEMPTS {
                match device.read(&mut data, Duration::from_millis(100)) {
                    Ok(0) => {}
                    Ok(size) => {
                        driver.enable_all(size >= LONG_REPORT);
                        break;
                    }
                    Err(_) => break,
                }
            }
        }
        // These have neither sensors nor rumble.
        ULTIMATE_2C_WIRED | ULTIMATE_2C_WIRELESS | ULTIMATE_2C_WIRELESS_2_4G => {}
        ULTIMATE_3 => {
            driver.enable_all(true);
            driver.has_sensor_time = true;
            if let Some(size) = read_feature(device, FEATURE_ULTIMATE_3, &mut data, ATTEMPTS) {
                driver.has_rumble = data[3] != 0;
                driver.has_trigger_rumble = data[3] & 0x02 != 0;
                if data[4] == 0 {
                    driver.has_sensors = false;
                    driver.has_sensor_time = false;
                }
                if size >= 17 && data[11] != 0 {
                    serial = Some(address(&data[11..17]));
                }
            }
        }
        _ => {
            if let Some(size) = read_feature(device, FEATURE_ENABLE_ENHANCED, &mut data, ATTEMPTS) {
                driver.enable_all(true);
                driver.has_sensor_time = size >= 14 && data[13] == HAS_SENSOR_TIME;
                if size >= 12 && data[10] != 0 {
                    serial = Some(address(&data[5..11]));
                }
            }
        }
    }
    driver.sensor_rate = sensor_rate(info, driver.has_sensor_time);
    driver.sensor_interval = Duration::from_secs(1) / driver.sensor_rate;

    let name = match info.product_id {
        SF30_PRO | SF30_PRO_BT => Some("8BitDo SF30 Pro"),
        SN30_PRO | SN30_PRO_BT => Some("8BitDo SN30 Pro"),
        PRO_2 | PRO_2_BT => Some("8BitDo Pro 2"),
        PRO_3 => Some("8BitDo Pro 3"),
        _ => None,
    };
    Some(Start {
        driver: Box::new(driver),
        name,
        serial,
        kind: None,
        ids: None,
        guid_type: 0,
        guid_version: None,
        mapping: None,
    })
}

fn read_feature(
    device: &dyn HidDevice,
    id: u8,
    data: &mut [u8; PACKET_LENGTH],
    attempts: usize,
) -> Option<usize> {
    for _ in 0..attempts {
        data.fill(0);
        data[0] = id;
        if let Ok(size @ 1..) = device.feature_report(data) {
            return Some(size);
        }
        thread::sleep(Duration::from_millis(10));
    }
    None
}

/// The Bluetooth address, which a report has with the last byte first.
fn address(bytes: &[u8]) -> String {
    let bytes = bytes.iter().rev().map(|byte| format!("{byte:02x}"));
    bytes.collect::<Vec<_>>().join("-")
}

/// How often the sensors are read in a second, as SDL's authors have seen it.
fn sensor_rate(info: &HidInfo, has_sensor_time: bool) -> u32 {
    let is_bluetooth = info.bus == Bus::Bluetooth;
    match info.product_id {
        SF30_PRO | SF30_PRO_BT | SN30_PRO | SN30_PRO_BT if is_bluetooth => 70,
        PRO_2 | PRO_2_BT | PRO_3 if is_bluetooth => 85,
        SF30_PRO | SF30_PRO_BT | SN30_PRO | SN30_PRO_BT | PRO_2 | PRO_2_BT | PRO_3 => {
            if has_sensor_time {
                200
            } else {
                100
            }
        }
        ULTIMATE_2_BT | ULTIMATE_2_WIRELESS if !is_bluetooth => 1000,
        _ => 120,
    }
}

fn stick(value: u8) -> i16 {
    const CENTER: f32 = 127.0;
    if value == 0x7f {
        return 0;
    }
    let value = f32::from(value) - CENTER;
    let to = (f32::from(i16::MIN), f32::from(i16::MAX));
    remap(value, (-CENTER, 255.0 - CENTER), to) as i16
}

fn trigger(value: u8) -> i16 {
    (i32::from(value) * 257 - 32768) as i16
}

fn send_sticks(joystick: &mut Joystick, values: &[u8]) {
    let axes = [Axis::LeftX, Axis::LeftY, Axis::RightX, Axis::RightY];
    for (axis, &value) in axes.into_iter().zip(values) {
        joystick.send_axis(axis as usize, stick(value));
    }
}

fn send_buttons(joystick: &mut Joystick, byte: u8, buttons: &[(u8, usize)]) {
    for &(mask, button) in buttons {
        joystick.send_button(button, byte & mask != 0);
    }
}

/// The buttons in the first of two bytes that all reports have in common.
const FIRST_BUTTONS: &[(u8, usize)] = &[
    (0x01, Button::South as usize),
    (0x02, Button::East as usize),
    (0x08, Button::West as usize),
    (0x10, Button::North as usize),
    (0x40, Button::LeftShoulder as usize),
    (0x80, Button::RightShoulder as usize),
];

/// The buttons in the second byte.
const SECOND_BUTTONS: &[(u8, usize)] = &[
    (0x04, Button::Back as usize),
    (0x08, Button::Start as usize),
    (0x10, Button::Guide as usize),
    (0x20, Button::LeftStick as usize),
    (0x40, Button::RightStick as usize),
];

impl EightBitDo {
    fn enable_all(&mut self, is_enabled: bool) {
        self.has_sensors = is_enabled;
        self.has_rumble = is_enabled;
        self.has_battery = is_enabled;
    }

    fn handle_report(&mut self, joystick: &mut Joystick, data: &[u8]) {
        let is_2c = matches!(
            self.product_id,
            ULTIMATE_2C_WIRED | ULTIMATE_2C_WIRELESS_2_4G
        );
        if data.len() == 64 && is_2c {
            handle_2c(joystick, data);
        } else if data.len() == 9 {
            handle_old(joystick, data);
        } else if data.len() >= 10 {
            self.handle_usual(joystick, data);
        }
    }

    /// `HIDAPI_Driver8BitDo_HandleStatePacket`.
    fn handle_usual(&mut self, joystick: &mut Joystick, data: &[u8]) {
        if !matches!(
            data[0],
            REPORT_PLAIN | REPORT_ENHANCED | REPORT_ENHANCED_BLUETOOTH
        ) {
            return;
        }
        joystick.send_hat(0, hat_from_clock(data[1]));
        send_buttons(joystick, data[8], FIRST_BUTTONS);
        let buttons = joystick.buttons().len();
        if buttons > PR {
            send_buttons(joystick, data[8], &[(0x20, PL), (0x04, PR)]);
        } else if buttons > R4 {
            send_buttons(joystick, data[8], &[(0x04, L4), (0x20, R4)]);
        }
        send_buttons(joystick, data[9], SECOND_BUTTONS);
        if buttons > SHARE {
            send_buttons(joystick, data[9], &[(0x80, SHARE)]);
        }
        if let Some(&byte) = data.get(10) {
            send_buttons(joystick, byte, &[(0x01, L4), (0x02, R4)]);
        }
        send_sticks(joystick, &data[2..6]);
        joystick.send_axis(Axis::LeftTrigger as usize, trigger(data[7]));
        joystick.send_axis(Axis::RightTrigger as usize, trigger(data[6]));

        if let Some(&byte) = data.get(14)
            && self.has_battery
        {
            joystick.send_battery(battery(byte));
        }
        if data.len() >= 27 && self.has_sensors && joystick.has_enabled_sensor() {
            self.handle_sensors(joystick, data);
        }
    }

    fn handle_sensors(&mut self, joystick: &mut Joystick, data: &[u8]) {
        if let Some(tick) = data.get(27..31)
            && self.has_sensor_time
        {
            let tick = u32::from_le_bytes([tick[0], tick[1], tick[2], tick[3]]);
            if self.last_tick != 0 {
                let microseconds = tick.wrapping_sub(self.last_tick);
                if microseconds < 100_000 {
                    self.sensor_interval = Duration::from_micros(microseconds.into());
                }
            }
            self.last_tick = tick;
        }
        // The computer's clock would be off by the changing time that reports
        // take, so this counts up what the controller's own clock should say.
        let time = self.sensor_time;
        self.sensor_time += self.sensor_interval;

        let value = |index: usize| {
            let at = 15 + index * 2;
            f32::from(i16::from_le_bytes([data[at], data[at + 1]]))
        };
        // The controller has X as roll, Y as pitch and Z as yaw.
        let rotated = |first: usize, scale: f32| {
            [
                -value(first + 1) * scale,
                value(first + 2) * scale,
                -value(first) * scale,
            ]
        };
        let gyroscope_scale = MAX_DEGREES_PER_SECOND.to_radians() / f32::from(i16::MAX);
        joystick.send_sensor(Sensor::Gyroscope, time, rotated(3, gyroscope_scale));
        joystick.send_sensor(Sensor::Accelerometer, time, rotated(0, ACCELERATION_SCALE));
    }

    fn rumble_report(&self) -> Vec<u8> {
        let [low, high] = self.rumble;
        let [left, right] = self.trigger_rumble;
        vec![0x05, low, high, left, right]
    }
}

fn battery(byte: u8) -> Battery {
    let percent = (byte & 0x7f).min(100);
    let state = if percent == 100 {
        PowerState::Charged
    } else if byte & 0x80 != 0 {
        PowerState::Charging
    } else {
        PowerState::Discharging
    };
    Battery { state, percent }
}

/// Reports of an SF30 Pro or SN30 Pro with old firmware over USB.
/// `HIDAPI_Driver8BitDo_HandleOldStatePacket`.
fn handle_old(joystick: &mut Joystick, data: &[u8]) {
    joystick.send_hat(0, hat_from_clock(data[2]));
    send_buttons(joystick, data[0], FIRST_BUTTONS);
    send_buttons(joystick, data[1], SECOND_BUTTONS);
    let digital = |mask: u8| {
        if data[1] & mask != 0 {
            i16::MAX
        } else {
            i16::MIN
        }
    };
    joystick.send_axis(Axis::LeftTrigger as usize, digital(0x01));
    joystick.send_axis(Axis::RightTrigger as usize, digital(0x02));
    send_sticks(joystick, &data[3..7]);
}

/// Reports of an Ultimate 2C. `HIDAPI_Driver8BitDo_Handle2CStatePacket`.
fn handle_2c(joystick: &mut Joystick, data: &[u8]) {
    joystick.send_hat(0, hat_from_clock(data[3]));
    send_buttons(joystick, data[1], FIRST_BUTTONS);
    send_buttons(joystick, data[1], &[(0x04, L4), (0x20, R4)]);
    send_buttons(joystick, data[2], SECOND_BUTTONS);
    send_sticks(joystick, &data[4..8]);
    joystick.send_axis(Axis::LeftTrigger as usize, trigger(data[9]));
    joystick.send_axis(Axis::RightTrigger as usize, trigger(data[8]));
}

impl Driver for EightBitDo {
    fn joystick(&self) -> Joystick {
        let mut joystick = Joystick::new_gamepad(match self.product_id {
            PRO_2 | PRO_2_BT | PRO_3 | ULTIMATE_2_BT | ULTIMATE_2_WIRELESS => PR + 1,
            ULTIMATE_2C_WIRED | ULTIMATE_2C_WIRELESS | ULTIMATE_2C_WIRELESS_2_4G => R4 + 1,
            ULTIMATE_3 => SHARE + 1,
            _ => L4,
        });
        if self.has_sensors {
            joystick.add_sensor(Sensor::Gyroscope, self.sensor_rate as f32);
            joystick.add_sensor(Sensor::Accelerometer, self.sensor_rate as f32);
        }
        joystick
    }

    fn update(
        &mut self,
        device: &dyn HidDevice,
        joystick: &mut Joystick,
        _: Duration,
    ) -> io::Result<()> {
        let mut data = [0; PACKET_LENGTH];
        loop {
            match device.read(&mut data, Duration::ZERO)? {
                0 => return Ok(()),
                size => self.handle_report(joystick, &data[..size]),
            }
        }
    }

    fn can_rumble(&self) -> bool {
        self.has_rumble
    }

    fn can_rumble_triggers(&self) -> bool {
        self.has_trigger_rumble
    }

    fn rumble(&mut self, low: u16, high: u16) -> Option<Vec<u8>> {
        self.has_rumble.then(|| {
            self.rumble = [low, high].map(|value| (value >> 8) as u8);
            self.rumble_report()
        })
    }

    fn rumble_triggers(&mut self, left: u16, right: u16) -> Option<Vec<u8>> {
        self.has_trigger_rumble.then(|| {
            self.trigger_rumble = [left, right].map(|value| (value >> 8) as u8);
            self.rumble_report()
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::hid::fake::FakeDevice;
    use crate::joystick::hat;

    fn info(product_id: u16) -> HidInfo {
        HidInfo {
            vendor_id: VENDOR_8BITDO,
            product_id,
            bus: Bus::Usb,
            ..Default::default()
        }
    }

    /// A report of an Ultimate 2 with nothing pressed.
    fn idle(len: usize) -> Vec<u8> {
        let mut report = vec![0; len];
        report[..8].copy_from_slice(&[0x04, 0x0f, 0x7f, 0x7f, 0x7f, 0x7f, 0, 0]);
        report
    }

    /// Lets a driver read the reports after an idle one that starts it.
    fn read(product_id: u16, reports: &[Vec<u8>]) -> Joystick {
        let device = FakeDevice::default();
        device.push(&reports[0]);
        let mut driver = start(&info(product_id), &device).unwrap().driver;
        let mut joystick = driver.joystick();
        joystick.enable_sensor(Sensor::Gyroscope, true);
        joystick.enable_sensor(Sensor::Accelerometer, true);
        for report in reports {
            device.push(report);
        }
        driver
            .update(&device, &mut joystick, Duration::ZERO)
            .unwrap();
        joystick
    }

    fn pressed(joystick: &Joystick) -> Vec<usize> {
        let buttons = joystick.buttons().iter().enumerate();
        buttons
            .filter_map(|(number, &is_down)| is_down.then_some(number))
            .collect()
    }

    #[test]
    fn every_button_of_the_ultimate_2() {
        let cases = [
            (8, 0x01, Button::South as usize),
            (8, 0x02, Button::East as usize),
            (8, 0x04, PR),
            (8, 0x08, Button::West as usize),
            (8, 0x10, Button::North as usize),
            (8, 0x20, PL),
            (8, 0x40, Button::LeftShoulder as usize),
            (8, 0x80, Button::RightShoulder as usize),
            (9, 0x04, Button::Back as usize),
            (9, 0x08, Button::Start as usize),
            (9, 0x10, Button::Guide as usize),
            (9, 0x20, Button::LeftStick as usize),
            (9, 0x40, Button::RightStick as usize),
            (10, 0x01, L4),
            (10, 0x02, R4),
        ];
        for (byte, mask, button) in cases {
            for len in [12, 34] {
                let mut report = idle(len);
                report[byte] = mask;
                let joystick = read(ULTIMATE_2_WIRELESS, &[idle(len), report.clone()]);
                assert_eq!(pressed(&joystick), [button], "byte {byte}, {mask:#x}");
                let joystick = read(ULTIMATE_2_WIRELESS, &[idle(len), report, idle(len)]);
                assert_eq!(pressed(&joystick), [], "byte {byte}, {mask:#x}");
            }
        }
    }

    #[test]
    fn sticks_triggers_and_hat() {
        let mut report = idle(34);
        report[1..8].copy_from_slice(&[3, 0, 255, 0x7f, 0x80, 255, 128]);
        let joystick = read(ULTIMATE_2_WIRELESS, &[idle(34), report]);
        assert_eq!(joystick.hats(), [hat::RIGHT | hat::DOWN]);
        let axes: Vec<_> = joystick.axes().collect();
        assert_eq!(axes[..3], [-32768, 32767, 0]);
        // Too small a change to count yet.
        assert_eq!(axes[3], 0);
        // The left trigger comes second.
        assert_eq!(axes[4..], [128, 32767]);
        // An up that is held from the start is not lost.
        let mut report = idle(34);
        report[1] = 0;
        assert_eq!(read(ULTIMATE_2_WIRELESS, &[report]).hats(), [hat::UP]);
    }

    #[test]
    fn battery_states() {
        let read = |byte| {
            let mut report = idle(34);
            report[14] = byte;
            read(ULTIMATE_2_WIRELESS, &[report]).battery()
        };
        let battery = |state, percent| Some(Battery { state, percent });
        assert_eq!(read(55), battery(PowerState::Discharging, 55));
        assert_eq!(read(0x80 | 55), battery(PowerState::Charging, 55));
        assert_eq!(read(0x80 | 100), battery(PowerState::Charged, 100));
        assert_eq!(read(100), battery(PowerState::Charged, 100));
    }

    #[test]
    fn sensors_are_turned_to_sdls_axes() {
        let mut report = idle(34);
        let values = [100i16, 200, 4096, 1000, -2000, 3000];
        for (bytes, value) in report[15..27].chunks_mut(2).zip(values) {
            bytes.copy_from_slice(&value.to_le_bytes());
        }
        let joystick = read(ULTIMATE_2_WIRELESS, &[idle(34), report]);
        let scale = 2000f32.to_radians() / 32767.0;
        let close = |a: [f32; 3], b: [f32; 3]| a.iter().zip(b).all(|(a, b)| (a - b).abs() < 1e-3);
        let gyroscope = joystick.sensor_data(Sensor::Gyroscope).unwrap();
        assert!(close(
            gyroscope,
            [2000.0 * scale, 3000.0 * scale, -1000.0 * scale]
        ));
        let acceleration = joystick.sensor_data(Sensor::Accelerometer).unwrap();
        let g = GRAVITY / 4096.0;
        assert!(close(acceleration, [-200.0 * g, GRAVITY, -100.0 * g]));
        assert_eq!(joystick.sensor_rate(Sensor::Gyroscope), Some(1000.0));
    }

    #[test]
    fn old_firmware_has_only_the_buttons() {
        let device = FakeDevice::default();
        device.push(&idle(12));
        let mut driver = start(&info(ULTIMATE_2_WIRELESS), &device).unwrap().driver;
        assert!(!driver.can_rumble());
        assert_eq!(driver.rumble(1, 1), None);
        assert_eq!(driver.joystick().sensor_rate(Sensor::Gyroscope), None);
    }

    #[test]
    fn rumble_reports() {
        let device = FakeDevice::default();
        device.push(&idle(34));
        let mut driver = start(&info(ULTIMATE_2_WIRELESS), &device).unwrap().driver;
        assert!(driver.can_rumble());
        assert_eq!(driver.rumble(0xffff, 0x80ff), Some(vec![5, 255, 128, 0, 0]));
        assert_eq!(driver.rumble_triggers(1, 1), None);

        // The Ultimate 3 has motors in the triggers, and all in one report.
        let mut feature = vec![0x30, 0, 0, 0x03, 1, 0, 0, 0, 0, 0, 0];
        feature.extend([0x66, 0x55, 0x44, 0x33, 0x22, 0x11]);
        let device = FakeDevice::default();
        device.set_feature(&feature);
        let start = start(&info(ULTIMATE_3), &device).unwrap();
        assert_eq!(start.serial.as_deref(), Some("11-22-33-44-55-66"));
        let mut driver = start.driver;
        assert_eq!(driver.rumble(0x100, 0x200), Some(vec![5, 1, 2, 0, 0]));
        assert_eq!(
            driver.rumble_triggers(0x300, 0x400),
            Some(vec![5, 1, 2, 3, 4])
        );
        assert_eq!(driver.joystick().buttons().len(), 16);
    }

    #[test]
    fn other_models_have_other_reports() {
        let mut report = vec![0; 64];
        report[..10].copy_from_slice(&[1, 0x25, 0x08, 6, 0x7f, 0x7f, 0x7f, 0x7f, 255, 0]);
        let joystick = read(ULTIMATE_2C_WIRED, &[report]);
        let expected = [Button::South as usize, Button::Start as usize, L4, R4];
        assert_eq!(pressed(&joystick), expected);
        assert_eq!(joystick.hats(), [hat::LEFT]);
        assert_eq!(joystick.axes().next_back_value(), 32767);

        let report = vec![0x01, 0x02, 0x0f, 0x7f, 0x7f, 0x7f, 0x7f, 0, 0];
        let joystick = read(SN30_PRO, &[report]);
        assert_eq!(pressed(&joystick), [0]);
        assert_eq!(joystick.axes().next_back_value(), 32767);
        assert_eq!(joystick.buttons().len(), 11);
    }

    trait LastValue {
        fn next_back_value(self) -> i16;
    }
    impl<I: Iterator<Item = i16>> LastValue for I {
        fn next_back_value(self) -> i16 {
            self.last().unwrap()
        }
    }

    #[test]
    fn strange_reports_do_no_harm() {
        for product_id in [ULTIMATE_2_WIRELESS, ULTIMATE_2C_WIRED, SN30_PRO, ULTIMATE_3] {
            let device = FakeDevice::default();
            device.push(&idle(34));
            device.set_feature(&[1; 34]);
            let mut driver = start(&info(product_id), &device).unwrap().driver;
            let mut joystick = driver.joystick();
            joystick.enable_sensor(Sensor::Gyroscope, true);
            for len in 1..=64 {
                for byte in [0, 1, 3, 4, 0xff] {
                    device.push(&vec![byte; len]);
                }
            }
            driver
                .update(&device, &mut joystick, Duration::ZERO)
                .unwrap();
        }
    }
}
