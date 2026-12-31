//! The parts of a controller as macOS tells about them, translated from SDL's
//! `SDL_iokitjoystick.c`. This decides which ones count and what their values
//! mean, and `macos` reads them.

use crate::drivers::generic::{PART_AXIS, PART_BUTTON, PART_HAT, REPORT_LENGTH};

const PAGE_GENERIC_DESKTOP: u32 = 0x01;
const PAGE_SIMULATION: u32 = 0x02;
const PAGE_BUTTON: u32 = 0x09;
const PAGE_CONSUMER: u32 = 0x0c;

/// Nacon's Revolution X Unlimited over Bluetooth, whose sticks have the center
/// at both ends of the range.
const NACON_REVOLUTION_X: (u16, u16) = (crate::ids::VENDOR_NACON_ALT, 0x0689);

/// `AddHIDElement`: whether a part is an axis, a button or a hat.
pub(super) fn part(usage_page: u32, usage: u32) -> Option<u8> {
    match (usage_page, usage) {
        // X, Y, Z, Rx, Ry, Rz, slider, dial and wheel.
        (PAGE_GENERIC_DESKTOP, 0x30..=0x38) => Some(PART_AXIS),
        (PAGE_GENERIC_DESKTOP, 0x39) => Some(PART_HAT),
        // Start, select, the main menu and the directional pad.
        (PAGE_GENERIC_DESKTOP, 0x3d | 0x3e | 0x85 | 0x90..=0x93) => Some(PART_BUTTON),
        // Rudder, throttle, accelerator and brake.
        (PAGE_SIMULATION, 0xba | 0xbb | 0xc4 | 0xc5) => Some(PART_AXIS),
        (PAGE_BUTTON | PAGE_CONSUMER, _) => Some(PART_BUTTON),
        _ => None,
    }
}

/// One part and its last value.
#[derive(Debug)]
pub(super) struct Element {
    /// One of `PART_*`.
    kind: u8,
    index: u8,
    /// The range that it should have.
    min: i32,
    max: i32,
    /// The lowest and highest value, with those that were seen.
    seen: (i32, i32),
    is_nacon: bool,
    last: Option<u16>,
}

impl Element {
    pub fn new(kind: u8, index: u8, (min, max): (i32, i32), id: (u16, u16)) -> Self {
        Self {
            kind,
            index,
            min,
            max,
            seen: (min, max),
            is_nacon: id == NACON_REVOLUTION_X,
            last: None,
        }
    }

    /// A report for `drivers::generic` if the value is new.
    pub fn update(&mut self, value: i32) -> Option<[u8; REPORT_LENGTH]> {
        self.seen = (self.seen.0.min(value), self.seen.1.max(value));
        let value = match self.kind {
            PART_AXIS => self.axis(value) as u16,
            PART_HAT => self.hat(value),
            _ => (value != 0).into(),
        };
        if self.last.replace(value) == Some(value) {
            return None;
        }
        let [low, high] = value.to_le_bytes();
        Some([self.kind, self.index, low, high])
    }

    /// `GetHIDScaledCalibratedState`.
    fn axis(&self, value: i32) -> i16 {
        let (min, max) = self.seen;
        if self.is_nacon && self.seen != (0, 255) {
            let value = if value >= 0 {
                value.saturating_sub(32767)
            } else {
                value.saturating_add(32768)
            };
            return clamp(value);
        }
        let length = (i64::from(max) - i64::from(min)) as f32;
        if length == 0.0 {
            return clamp(value);
        }
        let distance = (i64::from(value) - i64::from(min)) as f32;
        // The conversion keeps it in the range.
        (distance * 65535.0 / length - 32768.0) as i16
    }

    /// The direction in hundredths of a degree.
    fn hat(&self, value: i32) -> u16 {
        let value = i64::from(value) - i64::from(self.min);
        let eighths = match i64::from(self.max) - i64::from(self.min) + 1 {
            4 => value * 2,
            8 => value,
            _ => -1,
        };
        match eighths {
            0..8 => eighths as u16 * 4500,
            _ => 0xffff,
        }
    }
}

fn clamp(value: i32) -> i16 {
    value.clamp(i16::MIN.into(), i16::MAX.into()) as i16
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The value in the report for this one.
    fn value(element: &mut Element, value: i32) -> Option<u16> {
        let [_, _, low, high] = element.update(value)?;
        Some(u16::from_le_bytes([low, high]))
    }

    #[test]
    fn only_some_parts_count() {
        assert_eq!(part(1, 0x30), Some(PART_AXIS));
        assert_eq!(part(1, 0x39), Some(PART_HAT));
        assert_eq!(part(9, 1), Some(PART_BUTTON));
        assert_eq!(part(2, 0xc4), Some(PART_AXIS));
        assert_eq!(part(1, 0x3a), None);
        assert_eq!(part(0xff00, 1), None);
    }

    #[test]
    fn axes_have_the_whole_range() {
        let mut axis = Element::new(PART_AXIS, 3, (0, 255), (1, 1));
        assert_eq!(axis.update(0), Some([PART_AXIS, 3, 0, 0x80]));
        assert_eq!(axis.update(0), None);
        assert_eq!(value(&mut axis, 255), Some(32767));
        // It has more than it said.
        assert_eq!(value(&mut axis, 510), None);
        assert_eq!(value(&mut axis, 255), Some(0));
        let mut without = Element::new(PART_AXIS, 0, (0, 0), (1, 1));
        assert_eq!(value(&mut without, 0), Some(0));
    }

    #[test]
    fn hats_have_four_or_eight_directions() {
        let mut hat = Element::new(PART_HAT, 0, (1, 8), (1, 1));
        assert_eq!(value(&mut hat, 1), Some(0));
        assert_eq!(value(&mut hat, 0), Some(0xffff));
        assert_eq!(value(&mut hat, 8), Some(31500));
        let mut hat = Element::new(PART_HAT, 0, (0, 3), (1, 1));
        assert_eq!(value(&mut hat, 1), Some(9000));
        assert_eq!(value(&mut hat, 15), Some(0xffff));
        let mut hat = Element::new(PART_HAT, 0, (0, 315), (1, 1));
        assert_eq!(value(&mut hat, 90), Some(0xffff));
    }

    #[test]
    fn one_has_its_center_at_the_ends() {
        let mut axis = Element::new(PART_AXIS, 0, (-32768, 32767), NACON_REVOLUTION_X);
        assert_eq!(value(&mut axis, 32767), Some(0));
        assert_eq!(value(&mut axis, 0), Some(-32767i16 as u16));
        assert_eq!(value(&mut axis, -1), Some(32767));
    }
}
