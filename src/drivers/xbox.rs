//! Xbox controllers that macOS doesn't read by itself, translated from the
//! parts for them in SDL's `SDL_hidapi_xboxone.c` and `SDL_hidapi_xbox360.c`:
//! those with Bluetooth, and the ones that Steam makes up.
//!
//! On other systems the system reads all Xbox controllers.

use std::io;
use std::time::Duration;

use super::{Driver, Start, from_byte, hat_from_clock, send_buttons};
use crate::hid::{Bus, HidDevice, HidInfo, PACKET_LENGTH};
use crate::ids::*;
use crate::joystick::{Joystick, hat};
use crate::types::{Battery, Button, PowerState};

const REPORT_STATE: u8 = 0x01;
const REPORT_GUIDE: u8 = 0x02;
const REPORT_BATTERY: u8 = 0x04;

const BUTTON_COUNT: usize = 11;
/// The Share button or the first paddle.
const EXTRA: usize = 11;

pub(super) fn is_supported(info: &HidInfo) -> bool {
    cfg!(any(target_os = "macos", test)) && (is_bluetooth(info) || is_virtual(info))
}

fn is_bluetooth(info: &HidInfo) -> bool {
    info.bus == Bus::Bluetooth && XBOX_ONE_BLUETOOTH.contains(&(info.vendor_id, info.product_id))
}

/// `SDL_IsJoystickSteamVirtualGamepad`. Real ones have a version.
fn is_virtual(info: &HidInfo) -> bool {
    (info.vendor_id, info.product_id, info.version) == (XBOX_360_WIRED.0, XBOX_360_WIRED.1, 0)
}

pub(super) fn start(info: &HidInfo, _: &dyn HidDevice) -> Option<Start> {
    let id = (info.vendor_id, info.product_id);
    let driver: Box<dyn Driver> = if is_virtual(info) {
        Box::new(Virtual)
    } else {
        Box::new(XboxOne {
            has_share: id == XBOX_SERIES_BLUETOOTH,
            has_paddles: XBOX_ELITE_2_BLUETOOTH.contains(&id),
            has_guide_report: false,
            motors: [0; 4],
        })
    };
    Some(Start {
        driver,
        name: None,
        serial: None,
        kind: None,
        ids: None,
        guid_type: 0,
        guid_version: None,
        mapping: None,
    })
}

struct XboxOne {
    has_share: bool,
    has_paddles: bool,
    /// Whether Guide comes in a report of its own.
    has_guide_report: bool,
    /// The left and right triggers' and the low and high motor's strength.
    motors: [u8; 4],
}

impl XboxOne {
    /// `HIDAPI_DriverXboxOneBluetooth_HandleStatePacket`.
    fn handle_state(&self, joystick: &mut Joystick, data: &[u8]) {
        if data.len() == 16 {
            // The first firmware of the Xbox One S.
            const BUTTONS: [(usize, u8, usize); 10] = [
                (14, 0x01, Button::South as usize),
                (14, 0x02, Button::East as usize),
                (14, 0x04, Button::West as usize),
                (14, 0x08, Button::North as usize),
                (14, 0x10, Button::LeftShoulder as usize),
                (14, 0x20, Button::RightShoulder as usize),
                (14, 0x40, Button::Back as usize),
                (14, 0x80, Button::Start as usize),
                (15, 0x01, Button::LeftStick as usize),
                (15, 0x02, Button::RightStick as usize),
            ];
            send_buttons(joystick, data, &BUTTONS);
        } else {
            self.handle_buttons(joystick, data);
        }
        // From 1 to 8, and 0 in the center.
        joystick.send_hat(0, hat_from_clock(data[13].wrapping_sub(1)));
        let value = |at: usize| u16::from_le_bytes([data[at], data[at + 1]]);
        for (axis, at) in [1, 3, 5, 7].into_iter().enumerate() {
            joystick.send_axis(axis, value(at).wrapping_sub(0x8000) as i16);
        }
        for (axis, at) in [(4, 9), (5, 11)] {
            let value = (i32::from(value(at)) * 64 - 32768) as i16;
            // The highest one of 10 bits.
            let value = if value == 32704 { i16::MAX } else { value };
            joystick.send_axis(axis, value);
        }
    }

    /// `HIDAPI_DriverXboxOneBluetooth_HandleButtons`.
    fn handle_buttons(&self, joystick: &mut Joystick, data: &[u8]) {
        const BUTTONS: [(usize, u8, usize); 9] = [
            (14, 0x01, Button::South as usize),
            (14, 0x02, Button::East as usize),
            (14, 0x08, Button::West as usize),
            (14, 0x10, Button::North as usize),
            (14, 0x40, Button::LeftShoulder as usize),
            (14, 0x80, Button::RightShoulder as usize),
            (15, 0x08, Button::Start as usize),
            (15, 0x20, Button::LeftStick as usize),
            (15, 0x40, Button::RightStick as usize),
        ];
        send_buttons(joystick, data, &BUTTONS);
        if !self.has_guide_report {
            joystick.send_button(Button::Guide as usize, data[15] & 0x10 != 0);
        }
        // Older firmware has Back where Share is now.
        let is_back = data[15] & 0x04 != 0;
        let is_last = data[16] & 0x01 != 0;
        if self.has_share {
            joystick.send_button(Button::Back as usize, is_back);
            joystick.send_button(EXTRA, is_last);
        } else {
            joystick.send_button(Button::Back as usize, is_back || is_last);
        }
        // Where the paddles are, and the profile, which depends on the
        // firmware. In a profile they press other buttons.
        let paddles = match data.len() {
            _ if !self.has_paddles => return,
            55 => (33, 35),
            39 => (17, 19),
            20 => (19, 17),
            _ => return,
        };
        let pressed = if data[paddles.1] == 0 {
            data[paddles.0]
        } else {
            0
        };
        for number in 0..4 {
            joystick.send_button(EXTRA + number, pressed & 1 << number != 0);
        }
    }

    fn report(&self) -> Vec<u8> {
        let [left, right, low, high] = self.motors;
        vec![0x03, 0x0f, left, right, low, high, 0xff, 0, 0xeb]
    }
}

/// `HIDAPI_DriverXboxOne_HandleBatteryState`.
fn battery(flags: u8) -> Battery {
    Battery {
        state: if flags & 0x0c == 0 {
            PowerState::Charging
        } else {
            PowerState::Discharging
        },
        percent: [10, 40, 70, 100][usize::from(flags & 0x03)],
    }
}

/// Motors go up to 100.
fn percent(strength: u16) -> u8 {
    (strength / 655) as u8
}

impl Driver for XboxOne {
    fn joystick(&self) -> Joystick {
        let extras = if self.has_paddles {
            4
        } else {
            self.has_share.into()
        };
        Joystick::new_gamepad(BUTTON_COUNT + extras)
    }

    fn update(
        &mut self,
        device: &dyn HidDevice,
        joystick: &mut Joystick,
        _: Duration,
    ) -> io::Result<()> {
        let mut data = [0; PACKET_LENGTH];
        loop {
            let size = device.read(&mut data, Duration::ZERO)?;
            match (data[0], size) {
                (_, 0) => return Ok(()),
                (REPORT_STATE, 16..) => self.handle_state(joystick, &data[..size]),
                (REPORT_GUIDE, 2..) => {
                    self.has_guide_report = true;
                    joystick.send_button(Button::Guide as usize, data[1] & 0x01 != 0);
                }
                (REPORT_BATTERY, 2..) => joystick.send_battery(battery(data[1])),
                _ => {}
            }
        }
    }

    fn can_rumble(&self) -> bool {
        true
    }

    fn can_rumble_triggers(&self) -> bool {
        true
    }

    fn rumble_interval(&self) -> Duration {
        Duration::from_millis(50)
    }

    fn rumble(&mut self, low: u16, high: u16) -> Option<Vec<u8>> {
        self.motors[2..].copy_from_slice(&[low, high].map(percent));
        Some(self.report())
    }

    fn rumble_triggers(&mut self, left: u16, right: u16) -> Option<Vec<u8>> {
        self.motors[..2].copy_from_slice(&[left, right].map(percent));
        Some(self.report())
    }
}

/// Steam's own, which it uses to pass others on.
struct Virtual;

impl Driver for Virtual {
    fn joystick(&self) -> Joystick {
        Joystick::new_gamepad(BUTTON_COUNT)
    }

    /// `HIDAPI_DriverXbox360_HandleStatePacket`.
    fn update(
        &mut self,
        device: &dyn HidDevice,
        joystick: &mut Joystick,
        _: Duration,
    ) -> io::Result<()> {
        const BUTTONS: [(usize, u8, usize); 11] = [
            (2, 0x10, Button::Start as usize),
            (2, 0x20, Button::Back as usize),
            (2, 0x40, Button::LeftStick as usize),
            (2, 0x80, Button::RightStick as usize),
            (3, 0x01, Button::LeftShoulder as usize),
            (3, 0x02, Button::RightShoulder as usize),
            (3, 0x04, Button::Guide as usize),
            (3, 0x10, Button::South as usize),
            (3, 0x20, Button::East as usize),
            (3, 0x40, Button::West as usize),
            (3, 0x80, Button::North as usize),
        ];
        const HATS: [(u8, u8); 4] = [
            (0x01, hat::UP),
            (0x02, hat::DOWN),
            (0x04, hat::LEFT),
            (0x08, hat::RIGHT),
        ];
        let mut data = [0; PACKET_LENGTH];
        loop {
            match device.read(&mut data, Duration::ZERO)? {
                0 => return Ok(()),
                14.. if data[0] == 0 => {}
                _ => continue,
            }
            send_buttons(joystick, &data, &BUTTONS);
            let hats = HATS.iter().filter(|(mask, _)| data[2] & mask != 0);
            joystick.send_hat(0, hats.fold(hat::CENTERED, |hat, (_, bit)| hat | bit));
            for (axis, at) in [6, 8, 10, 12].into_iter().enumerate() {
                // Unlike a real one, this has down as positive.
                joystick.send_axis(axis, super::read_i16(&data, at));
            }
            joystick.send_axis(4, from_byte(data[4]));
            joystick.send_axis(5, from_byte(data[5]));
        }
    }

    fn can_rumble(&self) -> bool {
        true
    }

    fn rumble(&mut self, low: u16, high: u16) -> Option<Vec<u8>> {
        let [low, high] = [low, high].map(|strength| (strength >> 8) as u8);
        Some(vec![0, 0x08, 0, low, high, 0, 0, 0])
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::hid::fake::FakeDevice;

    fn info((vendor_id, product_id): (u16, u16), bus: Bus) -> HidInfo {
        HidInfo {
            vendor_id,
            product_id,
            bus,
            ..Default::default()
        }
    }

    fn read(info: &HidInfo, reports: &[Vec<u8>]) -> Joystick {
        assert!(is_supported(info));
        let device = FakeDevice::default();
        let mut driver = start(info, &device).unwrap().driver;
        let mut joystick = driver.joystick();
        reports.iter().for_each(|report| device.push(report));
        driver
            .update(&device, &mut joystick, Duration::ZERO)
            .unwrap();
        joystick
    }

    fn report(len: usize, changes: &[(usize, u8)]) -> Vec<u8> {
        let mut report = vec![0; len];
        report[0] = REPORT_STATE;
        for at in [2, 4, 6, 8] {
            report[at] = 0x80;
        }
        for &(at, value) in changes {
            report[at] = value;
        }
        report
    }

    fn pressed(joystick: &Joystick) -> Vec<usize> {
        let buttons = joystick.buttons().iter().enumerate();
        let buttons = buttons.filter(|(_, is_down)| **is_down);
        buttons.map(|(button, _)| button).collect()
    }

    const S: (u16, u16) = (VENDOR_MICROSOFT, 0x02fd);

    #[test]
    fn only_those_with_bluetooth() {
        assert!(!is_supported(&info(S, Bus::Usb)));
        assert!(!is_supported(&info((VENDOR_MICROSOFT, 0x02ea), Bus::Usb)));
        let mut wired = info(XBOX_360_WIRED, Bus::Usb);
        assert!(is_supported(&wired));
        wired.version = 1;
        assert!(!is_supported(&wired));
    }

    #[test]
    fn sticks_and_triggers() {
        let changes = [(1, 0xff), (2, 0xff), (4, 0), (9, 0xff), (10, 3), (13, 2)];
        let joystick = read(&info(S, Bus::Bluetooth), &[report(17, &changes)]);
        let axes: Vec<_> = joystick.axes().collect();
        assert_eq!(axes, [32767, -32768, 0, 0, 32767, -32768]);
        assert_eq!(joystick.hats(), [hat::UP | hat::RIGHT]);
        assert_eq!(pressed(&joystick), []);
    }

    #[test]
    fn buttons_depend_on_the_firmware() {
        let bluetooth = |id| info(id, Bus::Bluetooth);
        let back = Button::Back as usize;
        let guide = Button::Guide as usize;
        let old = report(16, &[(14, 0x44), (15, 0x02)]);
        let joystick = read(&bluetooth(S), &[old]);
        assert_eq!(pressed(&joystick), [Button::West as usize, back, 8]);
        let last = report(17, &[(15, 0x10), (16, 0x01)]);
        let joystick = read(&bluetooth(S), std::slice::from_ref(&last));
        assert_eq!(pressed(&joystick), [back, guide]);
        let joystick = read(
            &bluetooth(XBOX_SERIES_BLUETOOTH),
            std::slice::from_ref(&last),
        );
        assert_eq!(pressed(&joystick), [guide, EXTRA]);
        // Guide on its own.
        let joystick = read(&bluetooth(S), &[vec![2, 1], report(17, &[])]);
        assert_eq!(pressed(&joystick), [guide]);
    }

    #[test]
    fn paddles_only_without_a_profile() {
        let elite = info(XBOX_ELITE_2_BLUETOOTH[0], Bus::Bluetooth);
        for (len, paddles, profile) in [(55, 33, 35), (39, 17, 19), (20, 19, 17)] {
            let joystick = read(&elite, &[report(len, &[(paddles, 0x0a)])]);
            assert_eq!(pressed(&joystick), [EXTRA + 1, EXTRA + 3], "{len}");
            let mapped = report(len, &[(paddles, 0x0a), (profile, 1)]);
            assert_eq!(pressed(&read(&elite, &[mapped])), [], "{len}");
        }
        for len in 1..=64 {
            read(&elite, &[vec![1; len], vec![2; len], vec![4; len]]);
        }
    }

    #[test]
    fn battery_and_rumble() {
        let info = info(S, Bus::Bluetooth);
        let joystick = read(&info, &[vec![4, 0x86]]);
        let expected = Battery {
            state: PowerState::Discharging,
            percent: 70,
        };
        assert_eq!(joystick.battery(), Some(expected));
        let mut driver = start(&info, &FakeDevice::default()).unwrap().driver;
        driver.rumble(0xffff, 0x8000);
        let report = driver.rumble_triggers(0xffff, 0).unwrap();
        assert_eq!(report, [3, 15, 100, 0, 100, 50, 0xff, 0, 0xeb]);
    }

    #[test]
    fn steam_makes_up_controllers() {
        let info = info(XBOX_360_WIRED, Bus::Unknown);
        let mut report = vec![0; 20];
        report[2] = 0x11;
        report[3] = 0x14;
        report[5] = 0xff;
        report[9] = 0x40;
        let joystick = read(&info, &[report]);
        let expected = [Button::South, Button::Guide, Button::Start];
        assert_eq!(pressed(&joystick), expected.map(|button| button as usize));
        assert_eq!(joystick.hats(), [hat::UP]);
        let axes: Vec<_> = joystick.axes().collect();
        assert_eq!(axes, [0, 0x4000, 0, 0, -32768, 32767]);
    }
}
