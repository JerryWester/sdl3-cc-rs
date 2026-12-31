//! NVIDIA's SHIELD controllers of 2015 (V103) and 2017 (V104), translated from
//! SDL's `SDL_hidapi_shield.c`.

use std::io;
use std::time::Duration;

use super::{Driver, Start, hat_from_clock, send_buttons};
use crate::hid::{HidDevice, HidInfo, PACKET_LENGTH};
use crate::ids::*;
use crate::joystick::Joystick;
use crate::types::{Battery, Button, PowerState};

/// On macOS each report hangs for seconds, so SDL sends none.
const CAN_WRITE: bool = !cfg!(all(target_os = "macos", not(test)));

/// The button 11 is for sharing, but SDL has it as Guide.
const TOUCHPAD: usize = 12;
const MINUS: usize = 13;
const PLUS: usize = 14;

const REPORT_STATE: u8 = 0x01;
const REPORT_TOUCH: u8 = 0x02;
const REPORT_REPLY: u8 = 0x03;
const REPORT_COMMAND: u8 = 0x04;
/// Shorter ones get lost over Bluetooth.
const COMMAND_LENGTH: usize = 33;
const V103_STATE_LENGTH: usize = 16;

const COMMAND_BATTERY: u8 = 0x07;
const COMMAND_RUMBLE: u8 = 0x39;
const COMMAND_CHARGE: u8 = 0x3a;

const BATTERY_INTERVAL: Duration = Duration::from_secs(60);

pub(super) fn is_supported(info: &HidInfo) -> bool {
    info.vendor_id == VENDOR_NVIDIA
        && matches!(
            info.product_id,
            SHIELD_CONTROLLER_V103 | SHIELD_CONTROLLER_V104
        )
}

struct Shield {
    is_v103: bool,
    command_number: u8,
    is_charging: Option<bool>,
    /// From 0 to 5.
    battery_level: Option<u8>,
    battery_asked_at: Option<Duration>,
    outbox: Vec<Vec<u8>>,
}

pub(super) fn start(info: &HidInfo, _: &dyn HidDevice) -> Option<Start> {
    Some(Start {
        driver: Box::new(Shield {
            is_v103: info.product_id == SHIELD_CONTROLLER_V103,
            command_number: 0,
            is_charging: None,
            battery_level: None,
            battery_asked_at: None,
            outbox: Vec::new(),
        }),
        name: Some("NVIDIA SHIELD Controller"),
        serial: None,
        kind: None,
        ids: None,
        guid_type: 0,
        guid_version: None,
        mapping: None,
    })
}

/// Sticks and triggers have their center at 0x8000.
fn send_axes(joystick: &mut Joystick, data: &[u8], places: [usize; 6]) {
    for (axis, at) in places.into_iter().enumerate() {
        let value = u16::from_le_bytes([data[at], data[at + 1]]);
        joystick.send_axis(axis, value.wrapping_sub(0x8000) as i16);
    }
}

/// The common buttons, which are in one byte.
const fn common(byte: usize) -> [(usize, u8, usize); 8] {
    [
        (byte, 0x01, Button::South as usize),
        (byte, 0x02, Button::East as usize),
        (byte, 0x04, Button::West as usize),
        (byte, 0x08, Button::North as usize),
        (byte, 0x10, Button::LeftShoulder as usize),
        (byte, 0x20, Button::RightShoulder as usize),
        (byte, 0x40, Button::LeftStick as usize),
        (byte, 0x80, Button::RightStick as usize),
    ]
}

fn handle_v103(joystick: &mut Joystick, data: &[u8]) {
    const OTHERS: [(usize, u8, usize); 5] = [
        (2, 0x02, Button::Start as usize),
        (2, 0x08, PLUS),
        (2, 0x10, MINUS),
        (2, 0x40, Button::Back as usize),
        (2, 0x80, Button::Guide as usize),
    ];
    joystick.send_hat(0, hat_from_clock(data[3]));
    send_buttons(joystick, data, &common(1));
    send_buttons(joystick, data, &OTHERS);
    send_axes(joystick, data, [4, 6, 8, 10, 12, 14]);
}

fn handle_touchpad(joystick: &mut Joystick, data: &[u8]) {
    let part = |value: u8, first: f32, length: f32| (f32::from(value) - first) / length;
    joystick.send_button(TOUCHPAD, data[1] & 0x01 != 0);
    let is_down = data[1] & 0x80 == 0;
    let touch = [part(data[2], 112.0, 80.0), part(data[4], 64.0, 21.0), 1.0];
    joystick.send_touch(0, 0, is_down.then_some(touch));
}

fn handle_v104(joystick: &mut Joystick, data: &[u8]) {
    const OTHERS: [(usize, u8, usize); 3] = [
        (4, 0x01, Button::Start as usize),
        (17, 0x01, Button::Guide as usize),
        (17, 0x02, Button::Back as usize),
    ];
    joystick.send_hat(0, hat_from_clock(data[2]));
    send_buttons(joystick, data, &common(3));
    send_buttons(joystick, data, &OTHERS);
    send_axes(joystick, data, [9, 11, 13, 15, 19, 21]);
}

impl Shield {
    fn command(&mut self, command: u8, payload: &[u8]) -> Vec<u8> {
        let mut report = vec![REPORT_COMMAND, command, self.command_number];
        self.command_number = self.command_number.wrapping_add(1);
        report.extend(payload);
        report.resize(COMMAND_LENGTH, 0);
        report
    }

    fn ask(&mut self, command: u8) {
        if !CAN_WRITE {
            return;
        }
        let report = self.command(command, &[]);
        self.outbox.push(report);
    }

    fn handle_reply(&mut self, joystick: &mut Joystick, data: &[u8]) {
        match data[1] {
            COMMAND_CHARGE => self.is_charging = Some(data[3] != 0),
            COMMAND_BATTERY => self.battery_level = Some(data[5]),
            _ => return,
        }
        if let (Some(is_charging), Some(level)) = (self.is_charging, self.battery_level) {
            joystick.send_battery(Battery {
                state: if is_charging {
                    PowerState::Charging
                } else {
                    PowerState::Discharging
                },
                percent: level.min(5) * 20,
            });
        }
    }
}

impl Driver for Shield {
    fn joystick(&self) -> Joystick {
        let mut joystick = Joystick::new_gamepad(if self.is_v103 { 15 } else { 12 });
        if self.is_v103 {
            joystick.add_touchpad(1);
        }
        joystick
    }

    fn open(&mut self, _device: &dyn HidDevice, _player: usize) {
        self.battery_asked_at = None;
        self.ask(COMMAND_CHARGE);
    }

    fn update(
        &mut self,
        device: &dyn HidDevice,
        joystick: &mut Joystick,
        now: Duration,
    ) -> io::Result<()> {
        if self
            .battery_asked_at
            .is_none_or(|last| now >= last + BATTERY_INTERVAL)
        {
            self.battery_asked_at = Some(now);
            self.ask(COMMAND_BATTERY);
        }
        loop {
            let mut data = [0; PACKET_LENGTH];
            let size = device.read(&mut data, Duration::ZERO)?;
            match data[0] {
                _ if size == 0 => return Ok(()),
                REPORT_STATE if size == V103_STATE_LENGTH => handle_v103(joystick, &data),
                REPORT_STATE if size >= 23 => handle_v104(joystick, &data),
                REPORT_TOUCH => handle_touchpad(joystick, &data),
                REPORT_REPLY => self.handle_reply(joystick, &data),
                _ => {}
            }
        }
    }

    fn take_reports(&mut self) -> Vec<Vec<u8>> {
        std::mem::take(&mut self.outbox)
    }

    /// The second byte is the command.
    fn report_header_length(&self) -> usize {
        2
    }

    /// The data is a command and what goes with it.
    fn send_effect(&mut self, _device: &dyn HidDevice, data: &[u8]) -> io::Result<()> {
        let Some((&command, payload)) = data.split_first() else {
            return Err(io::ErrorKind::Unsupported.into());
        };
        if !CAN_WRITE || payload.len() > COMMAND_LENGTH - 3 {
            return Err(io::ErrorKind::Unsupported.into());
        }
        let report = self.command(command, payload);
        self.outbox.push(report);
        Ok(())
    }

    fn can_rumble(&self) -> bool {
        CAN_WRITE
    }

    fn rumble(&mut self, low: u16, high: u16) -> Option<Vec<u8>> {
        Some(if self.is_v103 {
            vec![0x01, 0, (low >> 8) as u8, 0, (high >> 8) as u8, 0, 0]
        } else {
            // These motors are strong. NVIDIA's driver does this too.
            let [low, high] = [low, high].map(|strength| (strength >> 11) as u8);
            self.command(COMMAND_RUMBLE, &[1, low, high])
        })
    }

    fn rumble_resend(&self) -> Duration {
        Duration::from_millis(if self.is_v103 { 2000 } else { 500 })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::hid::fake::FakeDevice;
    use crate::joystick::hat;

    fn setup(product_id: u16) -> (FakeDevice, Box<dyn Driver>, Joystick) {
        let info = HidInfo {
            vendor_id: VENDOR_NVIDIA,
            product_id,
            ..Default::default()
        };
        assert!(is_supported(&info));
        let device = FakeDevice::default();
        let mut driver = start(&info, &device).unwrap().driver;
        driver.open(&device, 0);
        let joystick = driver.joystick();
        (device, driver, joystick)
    }

    fn pressed(joystick: &Joystick) -> Vec<usize> {
        let buttons = joystick.buttons().iter().enumerate();
        buttons
            .filter_map(|(number, &is_down)| is_down.then_some(number))
            .collect()
    }

    #[test]
    fn v103() {
        let (device, mut driver, mut joystick) = setup(SHIELD_CONTROLLER_V103);
        let mut state = [0x80; V103_STATE_LENGTH];
        state[..4].copy_from_slice(&[1, 0x81, 0x98, 4]);
        for at in [4, 6, 8, 10] {
            state[at] = 0;
        }
        state[12..].copy_from_slice(&[0, 0, 0xff, 0xff]);
        device.push(&state);
        device.push(&[2, 0x01, 0x70, 0, 0x40]);
        let result = driver.update(&device, &mut joystick, Duration::ZERO);
        result.unwrap();
        let expected = [
            Button::South as usize,
            Button::Guide as usize,
            Button::RightStick as usize,
            TOUCHPAD,
            MINUS,
            PLUS,
        ];
        assert_eq!(pressed(&joystick), expected);
        assert_eq!(joystick.hats(), [hat::DOWN]);
        let axes: Vec<_> = joystick.axes().collect();
        assert_eq!(axes, [0, 0, 0, 0, -32768, 32767]);
        assert_eq!(
            driver.rumble(0xffff, 0x8000).unwrap(),
            [1, 0, 0xff, 0, 0x80, 0, 0]
        );
    }

    #[test]
    fn v104() {
        let (device, mut driver, mut joystick) = setup(SHIELD_CONTROLLER_V104);
        let mut state = [0; 33];
        state[..5].copy_from_slice(&[1, 0, 2, 0x02, 0x01]);
        state[17] = 0x03;
        device.push(&state);
        let mut reply = [0; 33];
        reply[..4].copy_from_slice(&[3, COMMAND_CHARGE, 0, 1]);
        device.push(&reply);
        reply[1..6].copy_from_slice(&[COMMAND_BATTERY, 1, 0, 0, 4]);
        device.push(&reply);
        let result = driver.update(&device, &mut joystick, Duration::ZERO);
        result.unwrap();
        let expected = [
            Button::East as usize,
            Button::Back as usize,
            Button::Guide as usize,
            Button::Start as usize,
        ];
        assert_eq!(pressed(&joystick), expected);
        assert_eq!(joystick.hats(), [hat::RIGHT]);
        assert_eq!(joystick.axes().next(), Some(-32768));
        let battery = joystick.battery().unwrap();
        assert_eq!((battery.percent, battery.state), (80, PowerState::Charging));

        let asked = |driver: &mut Box<dyn Driver>| -> Vec<Vec<u8>> {
            let reports = driver.take_reports();
            assert!(reports.iter().all(|report| report.len() == 33));
            reports.iter().map(|report| report[..3].to_vec()).collect()
        };
        assert_eq!(asked(&mut driver), [[4, 0x3a, 0], [4, 0x07, 1]]);
        for (seconds, count) in [(59, 0), (60, 1), (61, 0)] {
            let now = Duration::from_secs(seconds);
            driver.update(&device, &mut joystick, now).unwrap();
            assert_eq!(asked(&mut driver).len(), count);
        }
        let rumble = driver.rumble(0xffff, 0x8000).unwrap();
        assert_eq!(rumble[..7], [4, 0x39, 3, 1, 31, 16, 0]);
    }

    #[test]
    fn strange_reports_do_no_harm() {
        let (device, mut driver, mut joystick) = setup(SHIELD_CONTROLLER_V103);
        for id in 0..=255 {
            for len in 1..=64 {
                let mut report = vec![0xff; len];
                report[0] = id;
                device.push(&report);
            }
        }
        let result = driver.update(&device, &mut joystick, Duration::ZERO);
        result.unwrap();
    }

    #[test]
    fn touchpad_and_raw_commands() {
        let (device, mut driver, mut joystick) = setup(SHIELD_CONTROLLER_V103);
        device.push(&[2, 0x00, 0x98, 0, 0x55]);
        let result = driver.update(&device, &mut joystick, Duration::ZERO);
        result.unwrap();
        let finger = joystick.touchpads()[0][0];
        assert!(finger.is_down);
        assert_eq!((finger.x, finger.y), (0.5, 1.0));
        device.push(&[2, 0x80, 0x70, 0, 0x40]);
        let result = driver.update(&device, &mut joystick, Duration::ZERO);
        result.unwrap();
        assert!(!joystick.touchpads()[0][0].is_down);

        driver.take_reports();
        assert!(driver.send_effect(&device, &[]).is_err());
        assert!(driver.send_effect(&device, &[1; 32]).is_err());
        driver.send_effect(&device, &[0x39, 1, 2]).unwrap();
        let report = driver.take_reports().remove(0);
        assert_eq!((report[0], report[1], report.len()), (4, 0x39, 33));
        assert_eq!(report[3..6], [1, 2, 0]);
    }
}
