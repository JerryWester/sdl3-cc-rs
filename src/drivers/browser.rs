//! Controllers that a browser reads, translated from SDL's
//! `emscripten/SDL_sysjoystick.c`.
//!
//! The Gamepad API has no reports. `hid::browser` makes some, so that these
//! controllers can be treated as all others. A report has the number of buttons
//! and of axes, then for each button whether it is pressed and its value, and
//! then the axes' values.

#![cfg_attr(
    not(all(target_arch = "wasm32", target_os = "unknown")),
    allow(dead_code)
)]

use std::io;
use std::time::Duration;

use super::{Driver, Start};
use crate::hid::{HidDevice, HidInfo, Source};
use crate::ids::*;
use crate::joystick::{Joystick, hat};
use crate::mapping::directinput_fields;

/// More than any controller has, and what Emscripten allows.
pub(crate) const MAX_PARTS: usize = 64;
const BUTTON_LENGTH: usize = 5;
const AXIS_LENGTH: usize = 4;
pub(crate) const MAX_REPORT_LENGTH: usize = 2 + MAX_PARTS * (BUTTON_LENGTH + AXIS_LENGTH);

/// The feature report that tells what there is: this number, then the bits
/// `CAN_*`.
pub(crate) const FEATURE_ABILITIES: u8 = 0;
pub(crate) const CAN_RUMBLE: u8 = 1;
pub(crate) const CAN_RUMBLE_TRIGGERS: u8 = 2;

/// Added to the system's number if the browser knows what the parts are.
const IS_STANDARD: u8 = 0x80;
/// Added in Firefox, which leaves out some axes. Not in the GUID.
const IS_FIREFOX: u8 = 0x40;
const OS_WINDOWS: u8 = 5;

const XBOX_360: u16 = 0x02a1;
const XBOX_ONE_S: u16 = 0x02ea;
const XBOX_ONE_S_BLUETOOTH: u16 = 0x02e0;

/// SDL's mapping for all controllers in browsers.
const MAPPING: &str = "a:b0,b:b1,back:b6,dpdown:h0.4,dpleft:h0.8,dpright:h0.2,dpup:h0.1,\
    guide:b10,leftshoulder:b4,leftstick:b8,lefttrigger:a4,leftx:a0,lefty:a1,rightshoulder:b5,\
    rightstick:b9,righttrigger:a5,rightx:a2,righty:a3,start:b7,x:b2,y:b3,";

/// The Ultimate 2 as browsers on Windows number its parts, outside of Xbox mode.
/// Tested with a real one over Bluetooth, except for the upper two paddles,
/// whose numbers are those of gamecontrollerdb.txt.
const ULTIMATE_2: &str = "a:b0,b:b1,back:b10,dpdown:h0.4,dpleft:h0.8,dpright:h0.2,dpup:h0.1,\
    guide:b12,leftshoulder:b6,leftstick:b13,lefttrigger:a3,leftx:a0,lefty:a1,paddle1:b17,\
    paddle2:b16,paddle3:b2,paddle4:b5,rightshoulder:b7,rightstick:b14,righttrigger:a4,\
    rightx:a2,righty:a5,start:b11,x:b3,y:b4,";

/// The mapping for a controller that the browser has none for. SDL takes
/// `MAPPING` then, which fits hardly any of them.
fn raw_mapping(ids: (u16, u16), is_firefox: bool) -> Option<String> {
    if let (VENDOR_8BITDO, ULTIMATE_2_BT | ULTIMATE_2_WIRELESS) = ids {
        // Its triggers are the accelerator and brake of HID's simulation page.
        // Chrome gives them the first free places. Firefox leaves them out, and
        // has 0 in those places. So only the triggers' buttons are left there.
        return Some(if is_firefox {
            let mapping = ULTIMATE_2.replace("lefttrigger:a3", "lefttrigger:b8");
            mapping.replace("righttrigger:a4", "righttrigger:b9")
        } else {
            ULTIMATE_2.to_owned()
        });
    }
    // Chrome and Firefox number buttons as DirectInput does. But an axis has
    // the number of its HID usage, counted from X, while DirectInput counts only
    // those that are there.
    let fields = directinput_fields(ids)?;
    let mut numbers: Vec<_> = fields.split(',').filter_map(|f| Some(axis(f)?.1)).collect();
    numbers.sort_unstable();
    numbers.dedup();
    let places: &[(&str, &str)] = match (ids.0, &numbers[..]) {
        // The right stick is nearly always Z and Rz.
        (_, ["0", "1", "2", "3"]) => &[("3", "5")],
        // As the Ultimate 2, which has these numbers with DirectInput too.
        (VENDOR_8BITDO, ["0", "1", "3", "4"]) => &[("3", "2"), ("4", "5")],
        _ => &[],
    };
    let fields = fields.split_terminator(',').map(|field| {
        let moved = axis(field).and_then(|(start, number)| {
            let (_, place) = places.iter().find(|(old, _)| *old == number)?;
            let end = &field[start.len() + number.len()..];
            Some(format!("{start}{place}{end},"))
        });
        moved.unwrap_or_else(|| format!("{field},"))
    });
    Some(fields.collect())
}

/// What is before the number of an axis in a mapping's field, and the number.
fn axis(field: &str) -> Option<(&str, &str)> {
    let (_, input) = field.split_once(':')?;
    let number = input.trim_start_matches(['+', '-']).strip_prefix('a')?;
    let start = &field[..field.len() - number.len()];
    Some((start, number.trim_end_matches('~')))
}

/// `SDL_GetEmscriptenOSID`.
fn system(user_agent: &str) -> u8 {
    const NAMES: [&str; 5] = ["Android", "Linux", "iPhone", "Macintosh", "Windows"];
    let name = NAMES.iter().position(|name| user_agent.contains(name));
    name.map_or(0, |index| index as u8 + 1)
}

/// The connection that SDL assumes for a system.
pub(crate) fn guid_bus(kind: u8) -> u16 {
    match kind & !(IS_STANDARD | IS_FIREFOX) {
        0 => 0,
        // Android and iPhones.
        1 | 3 => 5,
        _ => 3,
    }
}

/// Vendor, product and name from what the browser calls the controller.
fn parse_id(id: &str) -> ((u16, u16), &str) {
    let hex = |text: &str| u16::from_str_radix(text, 16).ok();
    // Chrome: "Wireless Controller (STANDARD GAMEPAD Vendor: 054c Product: 09cc)".
    let after = |label: &str| {
        let start = id.find(label)? + label.len();
        hex(id.get(start..start + 4)?)
    };
    let end = [" (STANDARD GAMEPAD", " (Vendor:", " (XInput"]
        .iter()
        .find_map(|label| id.find(label))
        .unwrap_or(id.len());
    let name = id[..end].trim();
    if let (Some(vendor_id), Some(product_id)) = (after("Vendor: "), after("Product: ")) {
        return ((vendor_id, product_id), name);
    }
    // Firefox and Safari: "46d-c216-Logicool Dual Action".
    let mut parts = id.splitn(3, '-');
    if let (Some(vendor_id), Some(product_id), Some(name)) = (
        parts.next().and_then(hex),
        parts.next().and_then(hex),
        parts.next(),
    ) {
        return ((vendor_id, product_id), name.trim());
    }
    ((0, 0), name)
}

/// `Emscripten_JoyStickConnected`.
pub(crate) fn info(
    path: String,
    id: &str,
    is_standard: bool,
    can_rumble_triggers: bool,
    user_agent: &str,
) -> HidInfo {
    let system = system(user_agent);
    let (mut ids, name) = parse_id(id);
    if ids == (0, 0) && id.to_ascii_lowercase().contains("xinput") {
        // It only says that it is some Xbox controller.
        let product_id = match (can_rumble_triggers, guid_bus(system)) {
            (false, _) => XBOX_360,
            (true, 5) => XBOX_ONE_S_BLUETOOTH,
            (true, _) => XBOX_ONE_S,
        };
        ids = (VENDOR_MICROSOFT, product_id);
    }
    let mut kind = system;
    if is_standard {
        kind |= IS_STANDARD;
    }
    if user_agent.contains("Firefox") {
        kind |= IS_FIREFOX;
    }
    HidInfo {
        path,
        vendor_id: ids.0,
        product_id: ids.1,
        product: name.to_owned(),
        source: Source::Browser(kind),
        ..Default::default()
    }
}

/// Makes a report.
pub(crate) fn encode(buttons: &[(bool, f32)], axes: &[f32]) -> Vec<u8> {
    let buttons = &buttons[..buttons.len().min(MAX_PARTS)];
    let axes = &axes[..axes.len().min(MAX_PARTS)];
    let mut report = vec![buttons.len() as u8, axes.len() as u8];
    for (is_pressed, value) in buttons {
        report.push((*is_pressed).into());
        report.extend(value.to_le_bytes());
    }
    report.extend(axes.iter().flat_map(|value| value.to_le_bytes()));
    report
}

/// Whether each button is pressed and its value, and the axes' values.
type Parts = (Vec<(bool, f32)>, Vec<f32>);

fn decode(report: &[u8]) -> Option<Parts> {
    let (&[buttons, axes], rest) = report.split_first_chunk()?;
    let (buttons, axes) = (usize::from(buttons), usize::from(axes));
    let (buttons, rest) = rest.split_at_checked(buttons * BUTTON_LENGTH)?;
    let axes = rest.get(..axes * AXIS_LENGTH)?;
    let (buttons, _) = buttons.as_chunks::<BUTTON_LENGTH>();
    let buttons = buttons.iter().map(|&[is_pressed, a, b, c, d]| {
        let value = f32::from_le_bytes([a, b, c, d]);
        (is_pressed != 0, value)
    });
    let (axes, _) = axes.as_chunks();
    let axes = axes.iter().map(|&value| f32::from_le_bytes(value));
    Some((buttons.collect(), axes.collect()))
}

/// Which parts are what.
#[derive(Clone, Copy, Debug, Default)]
struct Layout {
    buttons: usize,
    axes: usize,
    /// Whether the buttons are in the order of the standard. The four of the
    /// directional pad are a hat then, and those of the triggers are left out.
    is_standard: bool,
    /// Whether the triggers' values have to come from their buttons.
    has_trigger_buttons: bool,
    /// Whether an axis is a hat.
    has_hat_axis: bool,
}

const FIRST_TRIGGER: usize = 6;
const FIRST_DIRECTION: usize = 12;
const HAT_AXIS: usize = 9;

impl Layout {
    fn new(kind: u8, buttons: usize, axes: usize) -> Self {
        let is_named = kind & IS_STANDARD != 0;
        let is_standard = is_named && buttons >= 16;
        Self {
            buttons,
            axes,
            is_standard,
            // Firefox has them as axes too.
            has_trigger_buttons: is_standard && axes == 4,
            // Browsers on Windows usually make this of a hat.
            has_hat_axis: !is_named && axes > HAT_AXIS && kind & !IS_STANDARD == OS_WINDOWS,
        }
    }

    /// The buttons that are left, in their order.
    fn button_places(self) -> impl Iterator<Item = usize> {
        (0..self.buttons).filter(move |index| {
            let is_other = (FIRST_TRIGGER..FIRST_TRIGGER + 2).contains(index)
                || (FIRST_DIRECTION..FIRST_DIRECTION + 4).contains(index);
            !(self.is_standard && is_other)
        })
    }
}

struct Browser {
    layout: Layout,
    guesses_mapping: bool,
    abilities: u8,
    /// Of the low and high motor and those in the left and right trigger.
    strengths: [u16; 4],
}

pub(super) fn start(info: &HidInfo, device: &dyn HidDevice) -> Option<Start> {
    let Source::Browser(kind) = info.source else {
        return None;
    };
    let is_firefox = kind & IS_FIREFOX != 0;
    let kind = kind & !IS_FIREFOX;
    let mut abilities = [FEATURE_ABILITIES, 0];
    let mut report = [0; MAX_REPORT_LENGTH];
    let result = device
        .feature_report(&mut abilities)
        .and_then(|_| device.read(&mut report, Duration::ZERO));
    let (buttons, axes) = match result {
        Ok(size) => decode(&report[..size])?,
        Err(err) => {
            log::warn!("could not ask for the parts of {info:?}: {err}");
            return None;
        }
    };
    let known = (kind == OS_WINDOWS)
        .then(|| raw_mapping((info.vendor_id, info.product_id), is_firefox))
        .flatten();
    Some(Start {
        driver: Box::new(Browser {
            guesses_mapping: kind & IS_STANDARD == 0 && known.is_none(),
            layout: Layout::new(kind, buttons.len(), axes.len()),
            abilities: abilities[1],
            strengths: [0; 4],
        }),
        name: None,
        serial: None,
        kind: None,
        ids: None,
        guid_type: kind,
        guid_version: None,
        mapping: known.or(Some(MAPPING.to_owned())),
    })
}

impl Browser {
    fn report(&self) -> Vec<u8> {
        let strengths = self.strengths.iter().flat_map(|one| one.to_le_bytes());
        std::iter::once(0).chain(strengths).collect()
    }
}

/// The strengths in a report, from 0 to 1.
pub(crate) fn decode_rumble(report: &[u8]) -> Option<[f64; 4]> {
    let report: &[u8; 9] = report.try_into().ok()?;
    Some([1, 3, 5, 7].map(|at| {
        let strength = u16::from_le_bytes([report[at], report[at + 1]]);
        f64::from(strength) / 65535.0
    }))
}

/// Browsers have -1 to 1.
fn to_axis(value: f32) -> i16 {
    (value * 32767.0) as i16
}

/// `SDL_GetHatFromEmscriptenAxis`. The directions are at odd sevenths from -1
/// on, clockwise.
fn hat_from_axis(value: f32) -> u8 {
    let direction = (value * 7.0 + 7.0) / 2.0;
    let nearest = direction.round();
    if (direction - nearest).abs() < 0.0001 && (0.0..=7.0).contains(&nearest) {
        super::hat_from_clock(nearest as u8)
    } else {
        hat::CENTERED
    }
}

impl Driver for Browser {
    fn joystick(&self) -> Joystick {
        let layout = self.layout;
        let buttons = layout.button_places().count();
        if layout.is_standard {
            let count = layout.axes + if layout.has_trigger_buttons { 2 } else { 0 };
            let rest = |axis| if matches!(axis, 4 | 5) { i16::MIN } else { 0 };
            let axes: Vec<_> = (0..count).map(rest).collect();
            Joystick::with_rest(&axes, buttons)
        } else {
            Joystick::new_generic(layout.axes, buttons, layout.has_hat_axis.into())
        }
    }

    fn guesses_mapping(&self) -> bool {
        self.guesses_mapping
    }

    /// `EMSCRIPTEN_JoystickUpdate`. There is only one report, which is new
    /// each time.
    fn update(
        &mut self,
        device: &dyn HidDevice,
        joystick: &mut Joystick,
        _: Duration,
    ) -> io::Result<()> {
        let mut report = [0; MAX_REPORT_LENGTH];
        let size = device.read(&mut report, Duration::ZERO)?;
        let Some((buttons, axes)) = decode(&report[..size]) else {
            return Ok(());
        };
        let layout = self.layout;
        // It could be another one by now.
        if (buttons.len(), axes.len()) != (layout.buttons, layout.axes) {
            return Ok(());
        }
        for (button, place) in layout.button_places().enumerate() {
            joystick.send_button(button, buttons[place].0);
        }
        for (axis, &value) in axes.iter().enumerate() {
            if layout.has_hat_axis && axis == HAT_AXIS {
                joystick.send_hat(0, hat_from_axis(value));
            } else {
                joystick.send_axis(axis, to_axis(value));
            }
        }
        if layout.has_trigger_buttons {
            for trigger in 0..2 {
                let (_, value) = buttons[FIRST_TRIGGER + trigger];
                joystick.send_axis(axes.len() + trigger, to_axis(value * 2.0 - 1.0));
            }
        }
        if layout.is_standard {
            let hats = [hat::UP, hat::DOWN, hat::LEFT, hat::RIGHT];
            let hats = hats.iter().zip(&buttons[FIRST_DIRECTION..]);
            let hats = hats.filter(|(_, (is_pressed, _))| *is_pressed);
            joystick.send_hat(0, hats.fold(hat::CENTERED, |all, (bit, _)| all | bit));
        }
        Ok(())
    }

    fn can_rumble(&self) -> bool {
        self.abilities & CAN_RUMBLE != 0
    }

    fn can_rumble_triggers(&self) -> bool {
        self.abilities & CAN_RUMBLE_TRIGGERS != 0
    }

    fn rumble(&mut self, low: u16, high: u16) -> Option<Vec<u8>> {
        self.strengths[..2].copy_from_slice(&[low, high]);
        self.can_rumble().then(|| self.report())
    }

    fn rumble_triggers(&mut self, left: u16, right: u16) -> Option<Vec<u8>> {
        self.strengths[2..].copy_from_slice(&[left, right]);
        self.can_rumble_triggers().then(|| self.report())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn browsers_have_different_names() {
        assert_eq!(
            parse_id("Wireless Controller (STANDARD GAMEPAD Vendor: 054c Product: 09cc)"),
            ((0x054c, 0x09cc), "Wireless Controller")
        );
        assert_eq!(
            parse_id("usb gamepad            (Vendor: 0810 Product: e501)"),
            ((0x0810, 0xe501), "usb gamepad")
        );
        assert_eq!(
            parse_id("46d-c216-Logicool Dual-Action"),
            ((0x046d, 0xc216), "Logicool Dual-Action")
        );
        assert_eq!(
            parse_id("Xbox 360 Controller (XInput STANDARD GAMEPAD)"),
            ((0, 0), "Xbox 360 Controller")
        );
        assert_eq!(parse_id("Some-Pad"), ((0, 0), "Some-Pad"));
        assert_eq!(parse_id("Vendor: é"), ((0, 0), "Vendor: é"));
        assert_eq!(parse_id(""), ((0, 0), ""));
    }

    #[test]
    fn axes_have_the_numbers_of_their_usages() {
        let has = |ids, wanted: &str| {
            let mapping = raw_mapping(ids, false).unwrap();
            let is_there = |field: &str| mapping.split(',').any(|other| other == field);
            assert!(wanted.split(',').all(is_there), "{mapping}");
        };
        has(
            (VENDOR_8BITDO, ULTIMATE_2_BT),
            "rightx:a2,righty:a5,lefttrigger:a3",
        );
        // Another one of 8BitDo's, and Logitech's Dual Action.
        has(
            (VENDOR_8BITDO, 0x6000),
            "rightx:a2,righty:a5,lefttrigger:b8,leftstick:b13",
        );
        has(
            (0x046d, 0xc216),
            "leftx:a0,lefty:a1,rightx:a2,righty:a5,a:b1",
        );
        assert_eq!(raw_mapping((1, 1), false), None);
        assert_eq!(axis("-lefty:-a12~"), Some(("-lefty:-a", "12")));
        assert_eq!(axis("a:b1"), None);
    }

    #[test]
    fn xinput_tells_no_ids() {
        let info = |triggers, agent| {
            let info = info(String::new(), "xinput", true, triggers, agent);
            (info.vendor_id, info.product_id, info.source)
        };
        let windows = "Mozilla/5.0 (Windows NT 10.0; Win64; x64)";
        assert_eq!(
            info(false, windows),
            (0x045e, 0x02a1, Source::Browser(0x85))
        );
        assert_eq!(info(true, windows), (0x045e, 0x02ea, Source::Browser(0x85)));
        let android = "Mozilla/5.0 (Linux; Android 10; K)";
        assert_eq!(info(true, android), (0x045e, 0x02e0, Source::Browser(0x81)));
        assert_eq!([0, 0x81, 2, 3, 0x85].map(guid_bus), [0, 5, 3, 5, 3]);
    }

    #[test]
    fn an_axis_can_be_a_hat() {
        let hats = [-7, -5, -3, -1, 1, 3, 5, 7].map(|n| hat_from_axis(n as f32 / 7.0));
        assert_eq!(hats, [1, 3, 2, 6, 4, 12, 8, 9]);
        assert_eq!(hat_from_axis(0.0), hat::CENTERED);
        assert_eq!(hat_from_axis(3.285_714), hat::CENTERED);
        assert_eq!(hat_from_axis(f32::NAN), hat::CENTERED);
    }

    #[test]
    fn reports_can_be_cut() {
        let report = encode(&[(true, 0.5); 3], &[1.0, -1.0]);
        let decoded = decode(&report).unwrap();
        assert_eq!(decoded, (vec![(true, 0.5); 3], vec![1.0, -1.0]));
        for length in 0..report.len() {
            assert_eq!(decode(&report[..length]), None);
        }
        let report = encode(&[(false, 0.0); 99], &[0.0; 99]);
        assert_eq!(report.len(), MAX_REPORT_LENGTH);
    }
}
