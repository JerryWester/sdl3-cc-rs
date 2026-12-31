//! Controllers with the open SInput protocol, translated from SDL's
//! `SDL_hidapi_sinput.c`. They tell themselves what parts they have. See
//! <https://docs.handheldlegend.com/s/sinput>.

use std::io;
use std::time::Duration;

use super::{Driver, Start, read_i16, read_u16};
use crate::hid::{HidDevice, HidInfo, PACKET_LENGTH};
use crate::ids::*;
use crate::joystick::Joystick;
use crate::types::{Battery, GamepadKind, PowerState, Sensor};

const REPORT_STATE: u8 = 0x01;
const REPORT_REPLY: u8 = 0x02;
const REPORT_COMMAND: u8 = 0x03;
const COMMAND_LENGTH: usize = 48;

const COMMAND_RUMBLE: u8 = 0x01;
const COMMAND_FEATURES: u8 = 0x02;
const COMMAND_PLAYER: u8 = 0x03;
const COMMAND_LIGHT: u8 = 0x04;
/// Rumble as by the usual motors, not with frequencies.
const RUMBLE_STRENGTHS: u8 = 2;

const GRAVITY: f32 = 9.80665;

/// The bits of the buttons, which are the same in the features and the state.
mod button {
    pub const FACES: u32 = 0xf;
    pub const DPAD_SHIFT: u32 = 4;
    pub const LEFT_STICK: u32 = 1 << 8;
    pub const RIGHT_STICK: u32 = 1 << 9;
    pub const LEFT_BUMPER: u32 = 1 << 10;
    pub const RIGHT_BUMPER: u32 = 1 << 11;
    pub const TRIGGERS: u32 = 3 << 12;
    pub const PADDLES_1: u32 = 3 << 14;
    pub const START: u32 = 1 << 16;
    pub const BACK: u32 = 1 << 17;
    pub const GUIDE: u32 = 1 << 18;
    pub const SHARE: u32 = 1 << 19;
    pub const PADDLES_2: u32 = 3 << 20;
    pub const TOUCHPAD_1: u32 = 1 << 22;
    pub const TOUCHPAD_2: u32 = 1 << 23;
    pub const MISC_SHIFT: u32 = 24;
}

pub(super) fn is_supported(info: &HidInfo) -> bool {
    SINPUT_CONTROLLERS.contains(&(info.vendor_id, info.product_id))
}

/// How many kinds there are of each part in `Styles`.
const STYLE_COUNTS: [u16; 7] = [4, 3, 4, 3, 4, 3, 5];

/// What parts a controller has. SDL puts this into the version in the id, so
/// that a mapping can be made from the id alone.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Styles {
    /// None, left, right or both.
    sticks: u16,
    bumpers: u16,
    /// None, axes, buttons or both.
    triggers: u16,
    paddle_pairs: u16,
    /// Back, then Guide too, then Share too.
    menu_buttons: u16,
    touchpads: u16,
    misc: u16,
}

impl Styles {
    fn to_version(self) -> u16 {
        let parts = [
            self.sticks,
            self.bumpers,
            self.triggers,
            self.paddle_pairs,
            self.menu_buttons,
            self.touchpads,
            self.misc,
        ];
        let parts = parts.into_iter().zip(STYLE_COUNTS);
        parts.fold(0, |version, (part, count)| version * count + part)
    }

    fn from_version(mut version: u16) -> Self {
        let mut parts = STYLE_COUNTS;
        for part in parts.iter_mut().rev() {
            let count = *part;
            *part = version % count;
            version /= count;
        }
        let [
            sticks,
            bumpers,
            triggers,
            paddle_pairs,
            menu_buttons,
            touchpads,
            misc,
        ] = parts;
        Self {
            sticks,
            bumpers,
            triggers,
            paddle_pairs,
            menu_buttons,
            touchpads,
            misc,
        }
    }
}

/// `SDL_CreateMappingStringForSInputGamepad`. `model` has the style of the main
/// buttons in the upper three bits.
pub(crate) fn mapping_fields(version: u16, model: u8) -> String {
    let styles = Styles::from_version(version);
    let face = match model >> 5 {
        2 => "axby",
        3 => "bayx",
        4 => "sony",
        _ => "abxy",
    };
    let has_left = matches!(styles.sticks, 1 | 3);
    let has_right = matches!(styles.sticks, 2 | 3);

    let mut axes = Vec::new();
    if has_left {
        axes.extend(["leftx", "lefty"]);
    }
    if has_right {
        axes.extend(["rightx", "righty"]);
    }
    if matches!(styles.triggers, 1 | 3) {
        axes.extend(["lefttrigger", "righttrigger"]);
    }

    // Share is misc1. The other buttons come behind it, and those that the
    // triggers and the second touchpad have behind them.
    let misc = |number: u16| format!("misc{number}");
    let mut next_misc = 2 + styles.misc;
    let mut buttons: Vec<String> = ["a", "b", "x", "y"].map(String::from).to_vec();
    let mut add = |names: &[&str]| buttons.extend(names.iter().map(|name| name.to_string()));
    if has_left {
        add(&["leftstick"]);
    }
    if has_right {
        add(&["rightstick"]);
    }
    add(&["leftshoulder", "rightshoulder"][..usize::from(styles.bumpers)]);
    match styles.triggers {
        2 => add(&["lefttrigger", "righttrigger"]),
        3 => {
            // As on GameCube controllers.
            next_misc = next_misc.max(3);
            add(&[&misc(next_misc), &misc(next_misc + 1)]);
            next_misc += 2;
        }
        _ => {}
    }
    if styles.paddle_pairs > 0 {
        add(&["paddle2", "paddle1"]);
    }
    add(&["start"]);
    add(&["back", "guide", "misc1"][..usize::from(styles.menu_buttons)]);
    if styles.paddle_pairs > 1 {
        add(&["paddle4", "paddle3"]);
    }
    if styles.touchpads > 0 {
        add(&["touchpad"]);
    }
    if styles.touchpads > 1 {
        add(&[&misc(next_misc)]);
    }
    for number in 0..styles.misc {
        add(&[&misc(2 + number)]);
    }

    let mut fields = format!("face:{face},");
    for (number, name) in axes.iter().enumerate() {
        fields += &format!("{name}:a{number},");
    }
    for (number, name) in buttons.iter().enumerate() {
        fields += &format!("{name}:b{number},");
    }
    fields + "dpup:h0.1,dpdown:h0.4,dpleft:h0.8,dpright:h0.2,"
}

struct SInput {
    can_rumble: bool,
    has_player_light: bool,
    has_accelerometer: bool,
    has_gyroscope: bool,
    has_left_stick: bool,
    has_right_stick: bool,
    has_analog_triggers: bool,
    has_light: bool,
    /// How many fingers each touchpad knows. A report has room for two in all.
    touchpads: Vec<usize>,
    sensor_rate: f32,
    accelerometer_scale: f32,
    gyroscope_scale: f32,
    /// The buttons that there are, without the directional pad.
    buttons: u32,
    /// The controller's clock in microseconds.
    last_sensor_time: Option<u32>,
    sensor_time: Duration,
}

/// Asks the controller what it has.
fn ask_features(device: &dyn HidDevice) -> Option<[u8; PACKET_LENGTH]> {
    let request = command(COMMAND_FEATURES, &[]);
    // This fails now and then.
    if !(0..8).any(|_| device.write(&request).is_ok()) {
        return None;
    }
    let mut data = [0; PACKET_LENGTH];
    for _ in 0..100 {
        let size = device.read(&mut data, Duration::from_millis(1)).ok()?;
        if size == PACKET_LENGTH && data[..2] == [REPORT_REPLY, COMMAND_FEATURES] {
            return Some(data);
        }
    }
    None
}

fn command(command: u8, payload: &[u8]) -> Vec<u8> {
    let mut report = vec![REPORT_COMMAND, command];
    report.extend(payload);
    report.resize(COMMAND_LENGTH, 0);
    report
}

/// `DeviceDynamicEncodingSetup`. Makes parts of what the controller says that
/// it has, and the buttons that go with them.
fn sanitize(reported: u32, features: u8) -> (Styles, u32) {
    use button::*;
    let has = |mask: u32| reported & mask != 0;
    let mut buttons = FACES | START;
    let mut styles = Styles::default();

    if features & 0x10 != 0 {
        styles.sticks |= 1;
        buttons |= LEFT_STICK;
    }
    if features & 0x20 != 0 {
        styles.sticks |= 2;
        buttons |= RIGHT_STICK;
    }
    let bumpers = reported & (LEFT_BUMPER | RIGHT_BUMPER);
    styles.bumpers = bumpers.count_ones() as u16;
    buttons |= bumpers;
    if features & 0xc0 != 0 {
        styles.triggers |= 1;
    }
    if has(TRIGGERS) {
        styles.triggers |= 2;
        buttons |= TRIGGERS;
    }
    if has(PADDLES_1) {
        styles.paddle_pairs = 1;
        buttons |= PADDLES_1;
        if has(PADDLES_2) {
            styles.paddle_pairs = 2;
            buttons |= PADDLES_2;
        }
    }
    let menu = [BACK, GUIDE, SHARE];
    if let Some(last) = menu.iter().rposition(|&mask| has(mask)) {
        styles.menu_buttons = last as u16 + 1;
        buttons |= menu[..=last].iter().sum::<u32>();
    }
    if has(TOUCHPAD_1) {
        styles.touchpads = 1;
        buttons |= TOUCHPAD_1;
        if has(TOUCHPAD_2) {
            styles.touchpads = 2;
            buttons |= TOUCHPAD_2;
        }
    }
    let misc = reported >> MISC_SHIFT & 0xf;
    if matches!(misc, 1 | 3 | 7 | 15) {
        styles.misc = misc.count_ones() as u16;
        buttons |= misc << MISC_SHIFT;
    }
    (styles, buttons)
}

pub(super) fn start(info: &HidInfo, device: &dyn HidDevice) -> Option<Start> {
    let reply = ask_features(device)?;
    let data = &reply[2..];
    let number = |at: usize| u16::from_le_bytes([data[at], data[at + 1]]);
    let has = |bit: u8| data[2] & 1 << bit != 0;
    let reported = u32::from_le_bytes([data[12], data[13], data[14], data[15]]);
    let (styles, buttons) = sanitize(reported, data[2]);
    let address = data[18..24].iter().map(|byte| format!("{byte:02x}"));
    let touchpads = match data[16] {
        _ if data[3] & 0x01 == 0 => vec![],
        // SDL always uses the first finger, even if the controller says 0.
        0 | 1 => vec![data[17].clamp(1, 2).into()],
        _ => vec![1, 1],
    };
    // SDL's numbers for the kinds start with one for unknown.
    let kind = usize::from(data[4]).checked_sub(1);
    let name = match (info.vendor_id, info.product_id) {
        GC_ULTIMATE => Some("HHL GC Ultimate"),
        PROGCC => Some("HHL ProGCC"),
        PS4_FIREBIRD => Some("Void Gaming PS4 FireBird"),
        VOID_GENESIS => Some("Void Gaming Void GENESIS"),
        BONZIRI_FIREBIRD => Some("Bonziri FireBird"),
        _ => None,
    };
    Some(Start {
        driver: Box::new(SInput {
            can_rumble: has(0),
            has_player_light: has(1),
            has_accelerometer: has(2),
            has_gyroscope: has(3),
            has_left_stick: has(4),
            has_right_stick: has(5),
            has_analog_triggers: has(6) || has(7),
            has_light: data[3] & 0x02 != 0,
            touchpads,
            sensor_rate: 1e6 / f32::from(number(6).max(1)),
            accelerometer_scale: GRAVITY * f32::from(number(8)) / 32768.0,
            gyroscope_scale: f32::from(number(10)).to_radians() / 32768.0,
            buttons,
            last_sensor_time: None,
            sensor_time: Duration::ZERO,
        }),
        name,
        serial: Some(address.collect::<Vec<_>>().join("-")),
        kind: kind.and_then(|kind| GamepadKind::ALL.get(kind).copied()),
        ids: None,
        guid_type: data[5],
        guid_version: Some(styles.to_version()),
        mapping: None,
    })
}

impl SInput {
    fn handle_state(&mut self, joystick: &mut Joystick, data: &[u8]) {
        let pressed = u32::from_le_bytes([data[3], data[4], data[5], data[6]]);
        let bits = (0..32).filter(|bit| self.buttons & 1 << bit != 0);
        for (button, bit) in bits.enumerate() {
            joystick.send_button(button, pressed & 1 << bit != 0);
        }
        // Up, down, left, right.
        use crate::joystick::hat::*;
        let directions = [UP, DOWN, LEFT, RIGHT].into_iter().enumerate();
        let directions =
            directions.filter(|(bit, _)| pressed >> button::DPAD_SHIFT & 1 << bit != 0);
        joystick.send_hat(
            0,
            directions.fold(CENTERED, |hat, (_, direction)| hat | direction),
        );

        let parts: [(bool, [usize; 2]); 3] = [
            (self.has_left_stick, [7, 9]),
            (self.has_right_stick, [11, 13]),
            (self.has_analog_triggers, [15, 17]),
        ];
        let places = parts.into_iter().filter(|(has, _)| *has);
        for (axis, at) in places.flat_map(|(_, places)| places).enumerate() {
            joystick.send_axis(axis, read_i16(data, at));
        }

        let percent = data[2].min(100);
        let battery = match data[1] {
            2 => Some((PowerState::Charging, percent)),
            3 => Some((PowerState::Charged, 100)),
            4 => Some((PowerState::Discharging, percent)),
            _ => None,
        };
        if let Some((state, percent)) = battery {
            joystick.send_battery(Battery { state, percent });
        }
        self.handle_sensors(joystick, data);

        let touchpads = self.touchpads.iter().enumerate();
        let fingers = touchpads.flat_map(|(number, &count)| (0..count).map(move |f| (number, f)));
        for ((touchpad, finger), at) in fingers.zip([35, 41]) {
            let part = |at| f32::from(read_i16(data, at)) / 65536.0 + 0.5;
            let pressure = read_u16(data, at + 4);
            let touch = [part(at), part(at + 2), f32::from(pressure) / 32768.0];
            joystick.send_touch(touchpad, finger, (pressure > 0).then_some(touch));
        }
    }

    fn handle_sensors(&mut self, joystick: &mut Joystick, data: &[u8]) {
        let time = u32::from_le_bytes([data[19], data[20], data[21], data[22]]);
        let passed = time.wrapping_sub(self.last_sensor_time.unwrap_or(time));
        self.last_sensor_time = Some(time);
        self.sensor_time += Duration::from_micros(passed.into());
        let axes = |at: usize, scale: f32| {
            let [x, y, z] = [at, at + 2, at + 4].map(|at| f32::from(read_i16(data, at)) * scale);
            [-x, z, -y]
        };
        let gyroscope = axes(29, self.gyroscope_scale);
        joystick.send_sensor(Sensor::Gyroscope, self.sensor_time, gyroscope);
        let acceleration = axes(23, self.accelerometer_scale);
        joystick.send_sensor(Sensor::Accelerometer, self.sensor_time, acceleration);
    }
}

impl Driver for SInput {
    fn joystick(&self) -> Joystick {
        let mut axes =
            vec![0; 2 * (usize::from(self.has_left_stick) + usize::from(self.has_right_stick))];
        if self.has_analog_triggers {
            axes.extend([i16::MIN; 2]);
        }
        let mut joystick = Joystick::with_rest(&axes, self.buttons.count_ones() as usize);
        if self.has_gyroscope {
            joystick.add_sensor(Sensor::Gyroscope, self.sensor_rate);
        }
        if self.has_accelerometer {
            joystick.add_sensor(Sensor::Accelerometer, self.sensor_rate);
        }
        for &fingers in &self.touchpads {
            joystick.add_touchpad(fingers);
        }
        joystick
    }

    fn open(&mut self, device: &dyn HidDevice, player: usize) {
        self.set_player(device, player);
    }

    fn set_player(&mut self, device: &dyn HidDevice, player: usize) {
        if self.has_player_light {
            let number = u8::try_from(player + 1).unwrap_or(u8::MAX);
            if let Err(err) = device.write(&command(COMMAND_PLAYER, &[number])) {
                log::debug!("could not show the player's number: {err}");
            }
        }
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
                PACKET_LENGTH if data[0] == REPORT_STATE => self.handle_state(joystick, &data),
                _ => {}
            }
        }
    }

    /// The second byte is the command.
    fn report_header_length(&self) -> usize {
        2
    }

    fn can_set_light(&self) -> bool {
        self.has_light
    }

    fn set_light(&mut self, device: &dyn HidDevice, color: [u8; 3]) -> io::Result<()> {
        device.write(&command(COMMAND_LIGHT, &color))
    }

    fn can_rumble(&self) -> bool {
        self.can_rumble
    }

    fn rumble(&mut self, low: u16, high: u16) -> Option<Vec<u8>> {
        let [low, high] = [low, high].map(|strength| (strength >> 8) as u8);
        // The zeros say whether to brake.
        let payload = [RUMBLE_STRENGTHS, low, 0, high, 0];
        self.can_rumble.then(|| command(COMMAND_RUMBLE, &payload))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::hid::fake::FakeDevice;
    use crate::joystick::hat;

    fn features(changes: &[(usize, u8)]) -> Vec<u8> {
        let mut reply = vec![0; 64];
        reply[..2].copy_from_slice(&[2, 2]);
        for &(at, value) in changes {
            reply[2 + at] = value;
        }
        reply
    }

    fn setup(reply: Vec<u8>) -> (FakeDevice, Start) {
        let info = HidInfo {
            vendor_id: PROGCC.0,
            product_id: PROGCC.1,
            ..Default::default()
        };
        assert!(is_supported(&info));
        let device = FakeDevice::default();
        assert!(start(&info, &device).is_none());
        // It goes on to send its state meanwhile.
        device.answer(move |report| match report[..2] {
            [3, 2] => vec![vec![1; 64], reply.clone()],
            _ => vec![],
        });
        let start = start(&info, &device).unwrap();
        device.written.lock().unwrap().clear();
        (device, start)
    }

    #[test]
    fn a_controller_with_everything() {
        let (device, start) = setup(features(&[
            (2, 0xff),
            (4, 7),
            (5, 0x60),
            (6, 0xe8), // 1000 µs
            (7, 0x03),
            (8, 8),
            (10, 0xd0), // 2000 °/s
            (11, 0x07),
            (12, 0xff),
            (13, 0xff),
            (14, 0xff),
            (15, 0x03),
            (18, 0xab),
        ]));
        assert_eq!(start.name, Some("HHL ProGCC"));
        assert_eq!(start.serial.as_deref(), Some("ab-00-00-00-00-00"));
        assert_eq!(start.kind, Some(GamepadKind::SwitchPro));
        let fields = mapping_fields(start.guid_version.unwrap(), start.guid_type);
        let expected = "face:bayx,leftx:a0,lefty:a1,rightx:a2,righty:a3,lefttrigger:a4,\
             righttrigger:a5,a:b0,b:b1,x:b2,y:b3,leftstick:b4,rightstick:b5,leftshoulder:b6,\
             rightshoulder:b7,misc4:b8,misc5:b9,paddle2:b10,paddle1:b11,start:b12,back:b13,\
             guide:b14,misc1:b15,paddle4:b16,paddle3:b17,touchpad:b18,misc6:b19,misc2:b20,\
             misc3:b21,dpup:h0.1,dpdown:h0.4,dpleft:h0.8,dpright:h0.2,";
        assert_eq!(fields, expected);

        let mut driver = start.driver;
        driver.open(&device, 1);
        let written = device.written.lock().unwrap().pop().unwrap();
        assert_eq!((&written[..3], written.len()), (&[3, 3, 2][..], 48));
        let mut joystick = driver.joystick();
        assert_eq!(joystick.buttons().len(), 22);
        assert_eq!(joystick.sensor_rate(Sensor::Gyroscope), Some(1000.0));
        for sensor in [Sensor::Gyroscope, Sensor::Accelerometer] {
            joystick.enable_sensor(sensor, true);
        }
        let mut state = [0; 64];
        // The first button, left, Start and the last one.
        state[..7].copy_from_slice(&[1, 4, 60, 0x41, 0, 0x01, 0x02]);
        state[8] = 0x80;
        state[16] = 0x80;
        state[17..19].copy_from_slice(&[0xff, 0x7f]);
        // 1 g upwards, and a quarter of the range around X.
        state[28] = 0x10;
        state[30] = 0xe0;
        device.push(&state);
        let result = driver.update(&device, &mut joystick, Duration::ZERO);
        result.unwrap();
        let buttons = joystick.buttons().iter().enumerate();
        let pressed: Vec<_> = buttons.filter(|(_, down)| **down).map(|(n, _)| n).collect();
        assert_eq!(pressed, [0, 12, 21]);
        assert_eq!(joystick.hats(), [hat::LEFT]);
        let axes: Vec<_> = joystick.axes().collect();
        assert_eq!(axes, [-32768, 0, 0, 0, -32768, 32767]);
        let battery = joystick.battery().unwrap();
        let expected = (60, PowerState::Discharging);
        assert_eq!((battery.percent, battery.state), expected);
        let [x, _, _] = joystick.sensor_data(Sensor::Gyroscope).unwrap();
        assert!((x - 500f32.to_radians()).abs() < 1e-3, "{x}");
        let [_, y, _] = joystick.sensor_data(Sensor::Accelerometer).unwrap();
        assert!((y - GRAVITY).abs() < 1e-3, "{y}");
        let rumble = driver.rumble(0xffff, 0x8000).unwrap();
        assert_eq!(rumble[..8], [3, 1, 2, 0xff, 0, 0x80, 0, 0]);
    }

    #[test]
    fn a_small_controller() {
        // One stick, buttons for the triggers, and Share without Back.
        let (_, start) = setup(features(&[(2, 0x10), (13, 0x34), (14, 0x08)]));
        assert_eq!(start.kind, None);
        let fields = mapping_fields(start.guid_version.unwrap(), start.guid_type);
        let expected = "face:abxy,leftx:a0,lefty:a1,a:b0,b:b1,x:b2,y:b3,leftstick:b4,\
             leftshoulder:b5,lefttrigger:b6,righttrigger:b7,start:b8,back:b9,guide:b10,misc1:b11,\
             dpup:h0.1,dpdown:h0.4,dpleft:h0.8,dpright:h0.2,";
        assert_eq!(fields, expected);
        let mut driver = start.driver;
        let joystick = driver.joystick();
        assert_eq!((joystick.buttons().len(), joystick.axes().len()), (12, 2));
        assert_eq!(driver.rumble(1, 1), None);
    }

    #[test]
    fn styles_fit_into_the_version() {
        let count = STYLE_COUNTS.iter().map(|&count| u32::from(count)).product();
        for version in (0..count).map(|version: u32| version as u16) {
            assert_eq!(Styles::from_version(version).to_version(), version);
        }
    }

    #[test]
    fn touchpads_and_light() {
        for (count, fingers, expected) in [(1, 2, vec![2]), (2, 5, vec![1, 1]), (0, 0, vec![1])] {
            let (device, start) = setup(features(&[(3, 0x03), (16, count), (17, fingers)]));
            let mut driver = start.driver;
            let mut joystick = driver.joystick();
            let mut state = [0; 64];
            state[0] = 1;
            state[35..47].copy_from_slice(&[0, 0x40, 0, 0xc0, 0, 0x40, 0, 0, 0, 0, 1, 0]);
            device.push(&state);
            let result = driver.update(&device, &mut joystick, Duration::ZERO);
            result.unwrap();
            let counts: Vec<_> = joystick.touchpads().iter().map(Vec::len).collect();
            assert_eq!(counts, expected);
            let fingers = joystick.touchpads().concat();
            let first = (fingers[0].x, fingers[0].y, fingers[0].pressure);
            assert_eq!(first, (0.75, 0.25, 0.5));
            assert!(fingers.iter().all(|finger| finger.is_down));

            assert!(driver.can_set_light());
            driver.set_light(&device, [7, 8, 9]).unwrap();
            let written = device.written.lock().unwrap().pop().unwrap();
            assert_eq!(
                (&written[..6], written.len()),
                (&[3, 4, 7, 8, 9, 0][..], 48)
            );
        }
        let (_, start) = setup(features(&[]));
        assert!(!start.driver.can_set_light());
        assert!(start.driver.joystick().touchpads().is_empty());
    }
}
