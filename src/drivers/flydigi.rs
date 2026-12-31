//! Flydigi's Apex and Vader controllers, translated from SDL's
//! `SDL_hidapi_flydigi.c`. The Apex 5, Apex 6 and Vader 5 Pro have a newer
//! protocol than the others.

use std::io;
use std::time::Duration;

use super::{Driver, Start, from_byte, read_i16, remap, send_buttons, send_sticks};
use crate::hid::{HidDevice, HidInfo, PACKET_LENGTH};
use crate::ids::*;
use crate::joystick::{Joystick, hat};
use crate::types::{Battery, Button, PowerState, Sensor};

const M1: usize = 11;
const M2: usize = 12;
const M3: usize = 13;
const M4: usize = 14;
/// Then come C and Z, two more shoulder buttons and one with a circle, as far
/// as the controller has them.
const FIRST_EXTRA: usize = 15;

const V1_REPORT_COMMAND: u8 = 0x05;
const V1_COMMAND_RUMBLE: u8 = 0x0f;
const V1_COMMAND_INFO: u8 = 0xec;

const V2_REPORT_COMMAND: u8 = 0x03;
const V2_MAGIC: [u8; 2] = [0x5a, 0xa5];
const V2_COMMAND_INFO: u8 = 0x01;
const V2_COMMAND_ARCHITECTURE: u8 = 0x07;
const V2_COMMAND_STATUS: u8 = 0x10;
const V2_STATUS_CHANGED: u8 = 0x11;
const V2_COMMAND_RUMBLE: u8 = 0x12;
const V2_COMMAND_ACQUIRE: u8 = 0x1c;
const V2_STATE: u8 = 0xef;

const REPORT_LENGTH: usize = 32;
/// The controller sends its state only to programs that ask for it this often.
const HEARTBEAT: Duration = Duration::from_secs(30);
/// Without a report for this long, something is wrong.
const INPUT_TIMEOUT: Duration = Duration::from_millis(100);
const STATUS_RETRY: Duration = Duration::from_secs(1);
const GRAVITY: f32 = 9.80665;

/// The numbers are part of the id, see `Guid::driver_type`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Model {
    Unknown = 0,
    Apex2 = 1,
    Apex3 = 2,
    Apex4 = 3,
    Apex5 = 4,
    Apex6 = 5,
    Vader2 = 16,
    Vader2Pro = 17,
    Vader3 = 18,
    Vader3Pro = 19,
    Vader4Pro = 20,
    Vader5Pro = 21,
}

impl Model {
    fn new(id: u8, product: &str) -> Self {
        match id {
            19 => Self::Apex2,
            24 | 26 | 29 => Self::Apex3,
            84 => Self::Apex4,
            20 | 21 | 23 => Self::Vader2,
            22 => Self::Vader2Pro,
            28 => Self::Vader3,
            80 | 81 => Self::Vader3Pro,
            85 | 91 | 105 => Self::Vader4Pro,
            128 | 129 | 133 | 134 => Self::Apex5,
            130 => Self::Vader5Pro,
            149 | 150 | 152 => Self::Apex6,
            _ => Self::from_product(product),
        }
    }

    /// Guesses from what the controller calls itself.
    fn from_product(product: &str) -> Self {
        let names = [
            ("VADER2", Self::Vader2),
            ("VADER3", Self::Vader3),
            ("VADER4", Self::Vader4Pro),
            ("Vader 5", Self::Vader5Pro),
            ("APEX2", Self::Apex2),
            ("APEX3", Self::Apex3),
            ("APEX4", Self::Apex4),
            ("APEX5", Self::Apex5),
            ("APEX6", Self::Apex6),
        ];
        let known = names.into_iter().find(|(name, _)| product.contains(name));
        known.map_or(Self::Unknown, |(_, model)| model)
    }

    fn name(self) -> Option<&'static str> {
        Some(match self {
            Self::Unknown => return None,
            Self::Apex2 => "Flydigi Apex 2",
            Self::Apex3 => "Flydigi Apex 3",
            Self::Apex4 => "Flydigi Apex 4",
            Self::Apex5 => "Flydigi Apex 5",
            Self::Apex6 => "Flydigi Apex 6",
            Self::Vader2 => "Flydigi Vader 2",
            Self::Vader2Pro => "Flydigi Vader 2 Pro",
            Self::Vader3 => "Flydigi Vader 3",
            Self::Vader3Pro => "Flydigi Vader 3 Pro",
            Self::Vader4Pro => "Flydigi Vader 4 Pro",
            Self::Vader5Pro => "Flydigi Vader 5 Pro",
        })
    }

    fn has_c_and_z(self) -> bool {
        self >= Self::Vader2
    }

    fn has_shoulder_macros(self) -> bool {
        matches!(self, Self::Apex5 | Self::Apex6 | Self::Vader5Pro)
    }

    fn has_circle(self) -> bool {
        self == Self::Vader5Pro
    }

    fn has_trigger_rumble(self) -> bool {
        self >= Self::Vader4Pro
    }

    fn button_count(self) -> usize {
        FIRST_EXTRA
            + 2 * usize::from(self.has_c_and_z())
            + 2 * usize::from(self.has_shoulder_macros())
            + usize::from(self.has_circle())
    }

    /// `None` for those that only have sensors for moving a mouse.
    fn sensors(self, is_wireless: bool) -> Option<Sensors> {
        let (gravity, degrees) = match self {
            Self::Apex4 => (800.0, [12750.0, 12750.0, -3500.0]),
            Self::Vader3Pro | Self::Vader4Pro => (256.0, [-72000.0, -72000.0, -1200.0]),
            Self::Apex5 | Self::Apex6 | Self::Vader5Pro => (4096.0, [2000.0; 3]),
            _ => return None,
        };
        let rate = match (self, is_wireless) {
            (Self::Apex5 | Self::Apex6, true) => 295,
            (Self::Apex5 | Self::Apex6, false) => 970,
            (Self::Vader5Pro, _) | (_, false) => 500,
            (_, true) => 1000,
        };
        Some(Sensors {
            rate,
            gravity,
            range: degrees.map(f32::to_radians),
        })
    }
}

#[derive(Clone, Copy, Debug)]
struct Sensors {
    /// Reports per second, as SDL's authors have measured it.
    rate: u32,
    /// The accelerometer's value for 1 g.
    gravity: f32,
    /// The gyroscope's greatest values, negative for a reversed axis.
    range: [f32; 3],
}

pub(super) fn is_supported(info: &HidInfo) -> bool {
    FLYDIGI_CONTROLLERS.contains(&(info.vendor_id, info.product_id))
        // The other parts of the older ones are for programs without a driver.
        && (info.vendor_id != VENDOR_FLYDIGI_V1 || info.interface == Some(2))
}

/// What a controller says about itself.
struct Info {
    model_id: u8,
    is_wireless: bool,
    serial: Option<String>,
}

pub(super) fn start(info: &HidInfo, device: &dyn HidDevice) -> Option<Start> {
    let is_v2 = info.vendor_id != VENDOR_FLYDIGI_V1;
    let has_report_id = !matches!(
        (info.vendor_id, info.product_id),
        FLYDIGI_VADER_5 | FLYDIGI_APEX_6
    );
    let found = if is_v2 {
        ask_v2(info, device, has_report_id)?
    } else {
        ask_v1(device)
    };
    let model = Model::new(found.model_id, &info.product);
    let mut driver = Flydigi {
        model,
        is_v2,
        has_report_id,
        sensors: model.sensors(found.is_wireless),
        sensor_time: Duration::ZERO,
        is_available: !is_v2,
        is_acquired: false,
        heartbeat_at: Duration::ZERO,
        ask_status_at: Duration::ZERO,
        last_report_at: Duration::ZERO,
        rumble: [0; 4],
    };
    if is_v2 {
        driver.send(device, V2_COMMAND_STATUS, &[]);
        if let Some(reply) = v2_reply(device, V2_COMMAND_STATUS) {
            driver.handle_status(device, &reply);
        }
    }
    Some(Start {
        driver: Box::new(driver),
        name: model.name(),
        serial: found.serial,
        kind: None,
        ids: None,
        guid_type: model as u8,
        guid_version: None,
        mapping: None,
    })
}

/// `HIDAPI_DriverFlydigi_InitControllerV1`.
fn ask_v1(device: &dyn HidDevice) -> Info {
    let mut request = [0; 12];
    request[..2].copy_from_slice(&[V1_REPORT_COMMAND, V1_COMMAND_INFO]);
    // The Vader 2 can take more than a second to answer.
    for _ in 0..30 {
        // This fails now and then.
        let _ = device.write(&request);
        for _ in 0..100 {
            let mut data = [0; PACKET_LENGTH];
            let Ok(size) = device.read(&mut data, Duration::from_millis(1)) else {
                break;
            };
            if size != REPORT_LENGTH || data[15] != V1_COMMAND_INFO {
                continue;
            }
            // Older ones don't say how they are connected.
            let firmware = u16::from_le_bytes([data[9], data[10]]);
            let serial = data[5..9].iter().map(|byte| format!("{byte:02x}"));
            return Info {
                model_id: data[3],
                is_wireless: firmware >= 0x6400 && data[13] == 0,
                serial: Some(serial.collect()),
            };
        }
    }
    Info {
        model_id: 0,
        is_wireless: false,
        serial: None,
    }
}

/// `HIDAPI_DriverFlydigi_InitControllerV2`.
fn ask_v2(info: &HidInfo, device: &dyn HidDevice, has_report_id: bool) -> Option<Info> {
    let ask = |command: u8, payload: &[u8]| {
        let report = v2_command(has_report_id, command, payload);
        device.write(&report).ok()?;
        v2_reply(device, command)
    };
    let reply = ask(V2_COMMAND_ARCHITECTURE, &[0, 0])?;
    let is_new = reply[3..5] == [1, 0];
    let reply = ask(V2_COMMAND_INFO, &[2, 0])?;
    let firmware = u16::from_be_bytes([reply[15], reply[16]]);
    let min_firmware = match (info.vendor_id, info.product_id) {
        FLYDIGI_APEX_5 => 0x7031,
        FLYDIGI_VADER_5 => 0x7141,
        _ => 0,
    };
    if firmware < min_firmware {
        log::warn!("the controller's firmware {firmware:x} is too old, {min_firmware:x} is needed");
        return None;
    }
    Some(Info {
        model_id: reply[5],
        is_wireless: reply[6] == if is_new { 1 } else { 2 },
        serial: None,
    })
}

fn v2_command(has_report_id: bool, command: u8, payload: &[u8]) -> Vec<u8> {
    let id = if has_report_id { V2_REPORT_COMMAND } else { 0 };
    let mut report = vec![id, V2_MAGIC[0], V2_MAGIC[1], command];
    report.extend(payload);
    report
}

/// Reads until the answer to a command comes, `GetReply`.
fn v2_reply(device: &dyn HidDevice, command: u8) -> Option<[u8; REPORT_LENGTH]> {
    for _ in 0..100 {
        let mut data = [0; PACKET_LENGTH];
        let size = device.read(&mut data, Duration::from_millis(1)).ok()?;
        if size == REPORT_LENGTH
            && let Some(report) = v2_report(&data[..size])
            && report[2] == command
        {
            return Some(report);
        }
    }
    None
}

/// The report without its id, which some controllers leave out.
fn v2_report(data: &[u8]) -> Option<[u8; REPORT_LENGTH]> {
    let data = match data {
        [first, ..] if *first == V2_MAGIC[0] => data,
        [_, rest @ ..] => rest,
        [] => return None,
    };
    if data.len() < REPORT_LENGTH - 1 || data[..2] != V2_MAGIC {
        return None;
    }
    let mut report = [0; REPORT_LENGTH];
    let size = data.len().min(REPORT_LENGTH);
    report[..size].copy_from_slice(&data[..size]);
    Some(report)
}

struct Flydigi {
    model: Model,
    is_v2: bool,
    has_report_id: bool,
    sensors: Option<Sensors>,
    sensor_time: Duration,
    /// Whether Flydigi's own program lets others have the controller.
    is_available: bool,
    is_acquired: bool,
    heartbeat_at: Duration,
    ask_status_at: Duration,
    last_report_at: Duration,
    /// The large and the small motor, the left and the right trigger.
    rumble: [u8; 4],
}

impl Flydigi {
    fn send(&self, device: &dyn HidDevice, command: u8, payload: &[u8]) {
        let report = v2_command(self.has_report_id, command, payload);
        if let Err(err) = device.write(&report) {
            log::debug!("could not send the command {command:#x}: {err}");
        }
    }

    fn acquire(&self, device: &dyn HidDevice, is_on: bool) {
        let mut payload = [0; 28];
        payload[..5].copy_from_slice(&[23, u8::from(is_on), b'S', b'D', b'L']);
        self.send(device, V2_COMMAND_ACQUIRE, &payload);
    }

    fn handle_status(&mut self, device: &dyn HidDevice, report: &[u8]) {
        let was_available = self.is_available;
        // This is "Allow third-party apps to take over mappings" in Flydigi's
        // Space Station.
        self.is_available = report[9] == 1;
        // That program can stop the state although others may have it.
        if self.is_available && was_available && self.is_acquired && report[6] == 0 {
            self.acquire(device, false);
            self.acquire(device, true);
        }
    }

    fn handle_info(&self, joystick: &mut Joystick, report: &[u8]) {
        let step = if self.model == Model::Apex6 { 10 } else { 20 };
        let percent = ((report[11] & 0x0f) * step).min(100);
        let (state, percent) = match report[11] >> 4 {
            0 => (PowerState::Discharging, percent),
            1 => (PowerState::Charging, percent),
            2 => (PowerState::Charged, 100),
            _ => return,
        };
        joystick.send_battery(Battery { state, percent });
    }

    /// The buttons are in four bytes, whose order depends on the protocol.
    fn send_buttons(&self, joystick: &mut Joystick, [a, b, c, d]: [u8; 4]) {
        const BUTTONS: [(usize, u8, usize); 15] = [
            (0, 0x10, Button::South as usize),
            (0, 0x20, Button::East as usize),
            (0, 0x40, Button::Back as usize),
            (0, 0x80, Button::West as usize),
            (1, 0x01, Button::North as usize),
            (1, 0x02, Button::Start as usize),
            (1, 0x04, Button::LeftShoulder as usize),
            (1, 0x08, Button::RightShoulder as usize),
            (1, 0x40, Button::LeftStick as usize),
            (1, 0x80, Button::RightStick as usize),
            (2, 0x04, M1),
            (2, 0x08, M2),
            (2, 0x10, M3),
            (2, 0x20, M4),
            (3, 0x08, Button::Guide as usize),
        ];
        let data = [a, b, c, d];
        // The bits are the same as those of a hat.
        let directions = match a & 0x0f {
            up_down if up_down & 5 == 5 => hat::CENTERED,
            left_right if left_right & 10 == 10 => hat::CENTERED,
            directions => directions,
        };
        joystick.send_hat(0, directions);
        send_buttons(joystick, &data, &BUTTONS);
        let extras = [
            (self.model.has_c_and_z(), 2, 0x01),
            (self.model.has_c_and_z(), 2, 0x02),
            (self.model.has_shoulder_macros(), 2, 0x40),
            (self.model.has_shoulder_macros(), 2, 0x80),
            (self.model.has_circle(), 3, 0x01),
        ];
        let extras = extras.into_iter().filter(|(has, ..)| *has);
        for (index, (_, byte, mask)) in extras.enumerate() {
            joystick.send_button(FIRST_EXTRA + index, data[byte] & mask != 0);
        }
    }

    fn send_sensors(&mut self, joystick: &mut Joystick, gyroscope: [f32; 3], gravity: [f32; 3]) {
        let Some(sensors) = &self.sensors else {
            return;
        };
        // The controller sends no time.
        self.sensor_time += Duration::from_secs(1) / sensors.rate;
        let time = self.sensor_time;
        joystick.send_sensor(Sensor::Gyroscope, time, gyroscope);
        let acceleration = gravity.map(|value| value * GRAVITY / sensors.gravity);
        joystick.send_sensor(Sensor::Accelerometer, time, acceleration);
    }

    fn handle_v1(&mut self, joystick: &mut Joystick, data: &[u8]) {
        if data.len() < REPORT_LENGTH - 1 || data[..2] != [0x04, 0xfe] {
            return;
        }
        // The buttons + and - are for the controller itself.
        self.send_buttons(joystick, [data[9], data[10], data[7], data[8]]);
        send_sticks(joystick, [data[17], data[19], data[21], data[22]]);
        joystick.send_axis(4, from_byte(data[23]));
        joystick.send_axis(5, from_byte(data[24]));
        let Some(Sensors { range, .. }) = self.sensors else {
            return;
        };
        let value =
            |low: usize, high: usize| f32::from(i16::from_le_bytes([data[low], data[high]]));
        let turn = [value(26, 27), value(18, 20), value(29, 30)];
        let gyroscope = [0, 1, 2].map(|axis| turn[axis] * range[axis] / 32767.0);
        let gravity = [-value(11, 12), value(15, 16), value(13, 14)];
        self.send_sensors(joystick, gyroscope, gravity);
    }

    fn handle_v2_state(&mut self, joystick: &mut Joystick, data: &[u8]) {
        self.send_buttons(joystick, [data[11], data[12], data[13], data[14]]);
        joystick.send_axis(0, read_i16(data, 3));
        joystick.send_axis(1, read_i16(data, 5).saturating_neg());
        joystick.send_axis(2, read_i16(data, 7));
        joystick.send_axis(3, read_i16(data, 9).saturating_neg());
        joystick.send_axis(4, from_byte(data[15]));
        joystick.send_axis(5, from_byte(data[16]));
        let Some(Sensors { range, .. }) = self.sensors else {
            return;
        };
        let value = |at: usize| f32::from(read_i16(data, at));
        let to_range = (-range[0], range[0]);
        let gyroscope = [value(17), value(21), -value(19)]
            .map(|value| remap(value, (-32768.0, 32767.0), to_range));
        let gravity = [value(23), value(27), -value(25)];
        self.send_sensors(joystick, gyroscope, gravity);
    }

    fn handle_v2(&mut self, device: &dyn HidDevice, joystick: &mut Joystick, data: &[u8]) {
        let Some(report) = v2_report(data) else {
            return;
        };
        match report[2] {
            V2_COMMAND_INFO => self.handle_info(joystick, &report),
            V2_STATUS_CHANGED => self.send(device, V2_COMMAND_STATUS, &[]),
            V2_COMMAND_STATUS => self.handle_status(device, &report),
            V2_STATE => self.handle_v2_state(joystick, &report),
            _ => {}
        }
    }

    /// Keeps the controller sending its state.
    fn maintain(&mut self, device: &dyn HidDevice, now: Duration) {
        if self.is_available && now >= self.heartbeat_at {
            self.acquire(device, true);
            self.is_acquired = true;
            self.send(device, V2_COMMAND_INFO, &[2, 0]);
            self.send(device, V2_COMMAND_STATUS, &[]);
            self.heartbeat_at = now + HEARTBEAT;
            // The answers need a moment too.
            self.last_report_at = now;
        } else if !self.is_available && now >= self.ask_status_at {
            self.send(device, V2_COMMAND_STATUS, &[]);
            self.ask_status_at = now + STATUS_RETRY;
        }
    }

    fn rumble_report(&self) -> Vec<u8> {
        let [low, high, left, right] = self.rumble;
        if self.is_v2 {
            let payload = [6, low, high, left, right, 0];
            v2_command(self.has_report_id, V2_COMMAND_RUMBLE, &payload)
        } else {
            vec![V1_REPORT_COMMAND, V1_COMMAND_RUMBLE, low, high, left, right]
        }
    }
}

impl Driver for Flydigi {
    fn joystick(&self) -> Joystick {
        let mut joystick = Joystick::new_gamepad(self.model.button_count());
        if let Some(Sensors { rate, .. }) = self.sensors {
            joystick.add_sensor(Sensor::Gyroscope, rate as f32);
            joystick.add_sensor(Sensor::Accelerometer, rate as f32);
        }
        joystick
    }

    fn is_connected(&self) -> bool {
        self.is_available
    }

    fn open(&mut self, _device: &dyn HidDevice, _player: usize) {
        self.rumble = [0; 4];
    }

    // There is no `close`: the controller lets go by itself after a while, and
    // others may be using it.

    fn update(
        &mut self,
        device: &dyn HidDevice,
        joystick: &mut Joystick,
        now: Duration,
    ) -> io::Result<()> {
        if self.is_v2 {
            self.maintain(device, now);
        }
        let was_available = self.is_available;
        let mut data = [0; PACKET_LENGTH];
        while self.is_available == was_available {
            let size = device.read(&mut data, Duration::ZERO)?;
            if size == 0 {
                break;
            }
            self.last_report_at = now;
            if self.is_v2 {
                self.handle_v2(device, joystick, &data[..size]);
            } else {
                self.handle_v1(joystick, &data[..size]);
            }
        }
        if now >= self.last_report_at + INPUT_TIMEOUT {
            self.heartbeat_at = now;
        }
        Ok(())
    }

    /// Up to the command.
    fn report_header_length(&self) -> usize {
        if self.is_v2 { 4 } else { 2 }
    }

    fn can_rumble(&self) -> bool {
        true
    }

    fn can_rumble_triggers(&self) -> bool {
        self.model.has_trigger_rumble()
    }

    fn rumble(&mut self, low: u16, high: u16) -> Option<Vec<u8>> {
        self.rumble[..2].copy_from_slice(&[low, high].map(|strength| (strength >> 8) as u8));
        Some(self.rumble_report())
    }

    fn rumble_triggers(&mut self, left: u16, right: u16) -> Option<Vec<u8>> {
        if !self.can_rumble_triggers() {
            return None;
        }
        self.rumble[2..].copy_from_slice(&[left, right].map(|strength| (strength >> 8) as u8));
        Some(self.rumble_report())
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicU8, Ordering};

    use super::*;
    use crate::hid::fake::FakeDevice;

    fn info((vendor_id, product_id): (u16, u16)) -> HidInfo {
        HidInfo {
            vendor_id,
            product_id,
            interface: Some(2),
            ..Default::default()
        }
    }

    fn pressed(joystick: &Joystick) -> Vec<usize> {
        let buttons = joystick.buttons().iter().enumerate();
        buttons.filter(|(_, down)| **down).map(|(n, _)| n).collect()
    }

    fn enable_sensors(joystick: &mut Joystick) {
        for sensor in [Sensor::Gyroscope, Sensor::Accelerometer] {
            joystick.enable_sensor(sensor, true);
        }
    }

    #[test]
    fn vader_4_pro() {
        let mut other_part = info(FLYDIGI_CONTROLLERS[0]);
        assert!(is_supported(&other_part));
        other_part.interface = Some(0);
        assert!(!is_supported(&other_part));

        let device = FakeDevice::default();
        device.answer(|_| {
            let mut reply = vec![0; 32];
            reply[3..11].copy_from_slice(&[85, 0, 0x12, 0x34, 0xab, 0xcd, 0x00, 0x68]);
            reply[15] = V1_COMMAND_INFO;
            vec![vec![4; 32], reply]
        });
        let start = start(&info(FLYDIGI_CONTROLLERS[0]), &device).unwrap();
        assert_eq!(start.name, Some("Flydigi Vader 4 Pro"));
        assert_eq!(start.serial.as_deref(), Some("1234abcd"));
        assert_eq!(start.guid_type, 20);
        let mut driver = start.driver;
        let mut joystick = driver.joystick();
        assert_eq!(joystick.sensor_rate(Sensor::Gyroscope), Some(1000.0));
        enable_sensors(&mut joystick);

        let mut state = [0; 32];
        // C, M4, Guide, up and left, A, Y.
        state[..11].copy_from_slice(&[4, 0xfe, 0, 0, 0, 0, 0, 0x21, 0x08, 0x19, 0x01]);
        // 1 g upwards.
        state[16] = 1;
        for (at, value) in [(17, 0), (19, 0x7f), (21, 255), (22, 0x7f), (23, 255)] {
            state[at] = value;
        }
        device.push(&state);
        let result = driver.update(&device, &mut joystick, Duration::ZERO);
        result.unwrap();
        let expected = [
            Button::South as usize,
            Button::North as usize,
            Button::Guide as usize,
            M4,
            FIRST_EXTRA,
        ];
        assert_eq!(pressed(&joystick), expected);
        assert_eq!(joystick.hats(), [hat::UP | hat::LEFT]);
        let axes: Vec<_> = joystick.axes().collect();
        assert_eq!(axes, [-32768, 0, 32767, 0, 32767, -32768]);
        let [_, y, _] = joystick.sensor_data(Sensor::Accelerometer).unwrap();
        assert!((y - GRAVITY).abs() < 1e-3, "{y}");
        assert_eq!(
            driver.rumble(0xffff, 0x8000).unwrap(),
            [5, 15, 255, 128, 0, 0]
        );
        let both = driver.rumble_triggers(0x4000, 0x2000).unwrap();
        assert_eq!(both, [5, 15, 255, 128, 0x40, 0x20]);
    }

    fn v2_message(command: u8, changes: &[(usize, u8)]) -> Vec<u8> {
        let mut report = vec![0; REPORT_LENGTH];
        report[..3].copy_from_slice(&[0x5a, 0xa5, command]);
        for &(at, value) in changes {
            report[at] = value;
        }
        report
    }

    /// A Vader 5 Pro, whose status is 1 if programs may have it.
    fn vader_5(firmware: u8, status: Arc<AtomicU8>) -> FakeDevice {
        let device = FakeDevice::default();
        device.answer(move |report| {
            assert_eq!(report[..3], [0, 0x5a, 0xa5]);
            vec![match report[3] {
                V2_COMMAND_ARCHITECTURE => v2_message(report[3], &[(3, 1)]),
                V2_COMMAND_INFO => {
                    let changes = [(5, 130), (6, 1), (11, 0x13), (15, 0x71), (16, firmware)];
                    v2_message(report[3], &changes)
                }
                V2_COMMAND_STATUS => {
                    let status = status.load(Ordering::Relaxed);
                    v2_message(report[3], &[(6, 1), (9, status)])
                }
                _ => return vec![],
            }]
        });
        device
    }

    /// The commands that were sent since the last time.
    fn commands(device: &FakeDevice) -> Vec<u8> {
        let written = std::mem::take(&mut *device.written.lock().unwrap());
        written.iter().map(|report| report[3]).collect()
    }

    #[test]
    fn vader_5_pro() {
        let status = Arc::new(AtomicU8::new(0));
        assert!(start(&info(FLYDIGI_VADER_5), &vader_5(0x40, status.clone())).is_none());

        let device = vader_5(0x41, status.clone());
        let start = start(&info(FLYDIGI_VADER_5), &device).unwrap();
        assert_eq!(start.name, Some("Flydigi Vader 5 Pro"));
        let mut driver = start.driver;
        assert!(!driver.is_connected());
        let mut joystick = driver.joystick();
        enable_sensors(&mut joystick);
        commands(&device);

        // Another program has it.
        let mut update = |milliseconds| {
            let now = Duration::from_millis(milliseconds);
            driver.update(&device, &mut joystick, now).unwrap();
            (driver.is_connected(), commands(&device))
        };
        let ask = V2_COMMAND_STATUS;
        assert_eq!(update(0), (false, vec![ask]));
        assert_eq!(update(500), (false, vec![]));
        status.store(1, Ordering::Relaxed);
        assert_eq!(update(1000), (true, vec![ask]));
        let heartbeat = vec![V2_COMMAND_ACQUIRE, V2_COMMAND_INFO, ask];
        assert_eq!(update(1010), (true, heartbeat.clone()));
        let state = v2_message(
            V2_STATE,
            &[
                (4, 0x80),
                (6, 0x80),
                (11, 0x25),
                (13, 0x82),
                (14, 0x01),
                (16, 255),
                (18, 0x40),
                (28, 0x10),
            ],
        );
        // One with an id is the same.
        device.push(&[&[4], &state[..31]].concat());
        assert_eq!(update(1100), (true, vec![]));
        // It has gone silent.
        assert_eq!(update(1200), (true, vec![]));
        assert_eq!(update(1210), (true, heartbeat));

        let expected = [
            Button::East as usize,
            FIRST_EXTRA + 1,
            FIRST_EXTRA + 3,
            FIRST_EXTRA + 4,
        ];
        assert_eq!(pressed(&joystick), expected);
        // Up and down at once is neither.
        assert_eq!(joystick.hats(), [hat::CENTERED]);
        let axes: Vec<_> = joystick.axes().collect();
        assert_eq!(axes, [-32768, 32767, 0, 0, -32768, 32767]);
        let [x, _, _] = joystick.sensor_data(Sensor::Gyroscope).unwrap();
        assert!((x - 1000f32.to_radians()).abs() < 1e-2, "{x}");
        let [_, y, _] = joystick.sensor_data(Sensor::Accelerometer).unwrap();
        assert!((y - GRAVITY).abs() < 1e-3, "{y}");
        let battery = joystick.battery().unwrap();
        assert_eq!((battery.percent, battery.state), (60, PowerState::Charging));
        let rumble = driver.rumble(0xffff, 0).unwrap();
        assert_eq!(rumble, [0, 0x5a, 0xa5, 0x12, 6, 255, 0, 0, 0, 0]);
    }

    #[test]
    fn models() {
        assert_eq!(Model::new(150, "").button_count(), 17);
        assert_eq!(Model::new(130, "").button_count(), 20);
        assert_eq!(Model::new(0, "Flydigi APEX3"), Model::Apex3);
        assert_eq!(Model::new(0, "Something"), Model::Unknown);
    }
}
