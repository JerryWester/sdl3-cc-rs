//! Devices that say that they are controllers, but aren't, and those that the
//! user doesn't want. From SDL's `SDL_joystick.c` and `SDL_gamepad.c`.

use std::env;

use crate::hid::HidInfo;
use crate::ids::XBOX_360_WIRED;

/// Keyboards, mice and the like. Most are from
/// <https://github.com/denilsonsa/udev-joystick-blacklist>.
#[rustfmt::skip]
const DEVICES: &[(u16, u16)] = &[
    (0x045e, 0x009d),
    (0x045e, 0x00b0),
    (0x045e, 0x00b4),
    (0x045e, 0x0730),
    (0x045e, 0x0745),
    (0x045e, 0x0748),
    (0x045e, 0x0750),
    (0x045e, 0x0768),
    (0x045e, 0x0773),
    (0x045e, 0x07a5),
    (0x045e, 0x07b2),
    (0x045e, 0x0800),
    (0x046d, 0xc30a), // Logitech, Inc. iTouch Composite keyboard
    (0x04d9, 0xa0df), // Tek Syndicate Mouse (E-Signal USB Gaming Mouse)
    (0x056a, 0x0010), // Wacom ET-0405 Graphire
    (0x056a, 0x0011), // Wacom ET-0405A Graphire2 (4x5)
    (0x056a, 0x0012), // Wacom ET-0507A Graphire2 (5x7)
    (0x056a, 0x0013), // Wacom CTE-430 Graphire3 (4x5)
    (0x056a, 0x0014), // Wacom CTE-630 Graphire3 (6x8)
    (0x056a, 0x0015), // Wacom CTE-440 Graphire4 (4x5)
    (0x056a, 0x0016), // Wacom CTE-640 Graphire4 (6x8)
    (0x056a, 0x0017), // Wacom CTE-450 Bamboo Fun (4x5)
    (0x056a, 0x0018), // Wacom CTE-650 Bamboo Fun 6x8
    (0x056a, 0x0019), // Wacom CTE-631 Bamboo One
    (0x056a, 0x00d1), // Wacom Bamboo Pen and Touch CTH-460
    (0x056a, 0x030e), // Wacom Intuos Pen (S) CTL-480
    (0x09da, 0x054f), // A4 Tech Co., G7 750 mouse
    (0x09da, 0x1410), // A4 Tech Co., Ltd Bloody AL9 mouse
    (0x09da, 0x3043), // A4 Tech Co., Ltd Bloody R8A Gaming Mouse
    (0x09da, 0x31b5), // A4 Tech Co., Ltd Bloody TL80 Terminator Laser Gaming Mouse
    (0x09da, 0x3997), // A4 Tech Co., Ltd Bloody RT7 Terminator Wireless
    (0x09da, 0x3f8b), // A4 Tech Co., Ltd Bloody V8 mouse
    (0x09da, 0x51f4), // Modecom MC-5006 Keyboard
    (0x09da, 0x5589), // A4 Tech Co., Ltd Terminator TL9 Laser Gaming Mouse
    (0x09da, 0x7b22), // A4 Tech Co., Ltd Bloody V5
    (0x09da, 0x7f2d), // A4 Tech Co., Ltd Bloody R3 mouse
    (0x09da, 0x8090), // A4 Tech Co., Ltd X-718BK Oscar Optical Gaming Mouse
    (0x09da, 0x9033), // A4 Tech Co., X7 X-705K
    (0x09da, 0x9066), // A4 Tech Co., Sharkoon Fireglider Optical
    (0x09da, 0x9090), // A4 Tech Co., Ltd XL-730K / XL-750BK / XL-755BK Laser Mouse
    (0x09da, 0x90c0), // A4 Tech Co., Ltd X7 G800V keyboard
    (0x09da, 0xf012), // A4 Tech Co., Ltd Bloody V7 mouse
    (0x09da, 0xf32a), // A4 Tech Co., Ltd Bloody B540 keyboard
    (0x09da, 0xf613), // A4 Tech Co., Ltd Bloody V2 mouse
    (0x09da, 0xf624), // A4 Tech Co., Ltd Bloody B120 Keyboard
    (0x1b1c, 0x1b3c), // Corsair Harpoon RGB gaming mouse
    (0x1d57, 0xad03), // [T3] 2.4GHz and IR Air Mouse Remote Control
    (0x1e7d, 0x2e4a), // Roccat Tyon Mouse
    (0x20a0, 0x422d), // Winkeyless.kr Keyboards
    (0x2516, 0x001f), // Cooler Master Storm Mizar Mouse
    (0x2516, 0x0028), // Cooler Master Storm Alcor Mouse
    (0x04d9, 0x8008), // OBINLB USB-HID Keyboard (Anne Pro II)
    (0x04d9, 0x8009), // OBINLB USB-HID Keyboard (Anne Pro II)
    (0x04d9, 0xa292), // OBINLB USB-HID Keyboard (Anne Pro II)
    (0x04d9, 0xa293), // OBINLB USB-HID Keyboard (Anne Pro II)
    (0x04f2, 0xa13c), // HP Deluxe Webcam KQ246AA
    (0x0e6f, 0x018a), // PDP REALMz Wireless Controller for Switch, USB charging
    (0x1532, 0x0266), // Razer Huntsman V2 Analog, non-functional DInput device
    (0x1532, 0x0282), // Razer Huntsman Mini Analog, non-functional DInput device
    (0x20d6, 0x0002), // PowerA Enhanced Wireless Controller for Nintendo Switch (charging port only)
    (0x256c, 0x006d), // Huion Tablet_GS1331, Huion Tablet_GS1331 Touch Strip
    (0x256c, 0x006e), // Huion Tablet Kamvas Pro 22, Huion Tablet Kamvas Pro 22 Touch Strip
    (0x26ce, 0x01a2), // ASRock LED Controller
    (0x3297, 0x1969), // Moonlander MK1 Keyboard
    (0x3434, 0x0121), // Keychron Q3 System Control
    (0x3434, 0x0163), // Keychron Q6 System Control
    (0x3434, 0x0211), // Keychron K1 Pro System Control
    (0x3434, 0x02a0), // Keychron K10 Pro System Control
    (0x3434, 0x0353), // Keychron V5 System Control
    (0x3434, 0xd030), // Keychron Link
    (0x0b05, 0x18e3), // ROG Chakram (wired) Mouse
    (0x0b05, 0x18e5), // ROG Chakram (wireless) Mouse
    (0x0b05, 0x1906), // ROG Pugio II
    (0x0b05, 0x1958), // ROG Chakram Core Mouse
    (0x0b05, 0x1a18), // ROG Chakram X (wired) Mouse
    (0x0b05, 0x1a1a), // ROG Chakram X (wireless) Mouse
    (0x0b05, 0x1a1c), // ROG Chakram X (Bluetooth) Mouse
];

/// The controller that Steam makes up for the real ones it has taken.
const STEAM_VIRTUAL_GAMEPAD: (u16, u16) = (0x28de, 0x11ff);

/// Whether a device has to be left alone. `SDL_ShouldIgnoreJoystick`.
///
/// Steam tells in the environment which controllers it takes care of.
pub(crate) fn is_ignored(info: &HidInfo) -> bool {
    is_ignored_with(info, |name| env::var(name).ok())
}

fn is_ignored_with(info: &HidInfo, variable: impl Fn(&str) -> Option<String>) -> bool {
    let id = (info.vendor_id, info.product_id);
    if DEVICES.contains(&id) || is_name_ignored(&info.product) {
        return true;
    }
    let is_virtual = if cfg!(target_os = "macos") {
        // `hid::macos` gives real ones another version.
        id == XBOX_360_WIRED && info.version == 0
    } else {
        id == STEAM_VIRTUAL_GAMEPAD
    };
    if is_virtual {
        let value = variable("SDL_GAMECONTROLLER_ALLOW_STEAM_VIRTUAL_GAMEPAD");
        let is_allowed = value.is_some_and(|value| {
            !value.is_empty() && value != "0" && !value.eq_ignore_ascii_case("false")
        });
        return !is_allowed;
    }
    let list = |name| variable(name).map_or(Vec::new(), |text| parse_ids(&text));
    let allowed = list("SDL_GAMECONTROLLER_IGNORE_DEVICES_EXCEPT");
    if allowed.is_empty() {
        list("SDL_GAMECONTROLLER_IGNORE_DEVICES").contains(&id)
    } else {
        !allowed.contains(&id)
    }
}

fn is_name_ignored(name: &str) -> bool {
    let words = [
        "Synaptics ",
        "Trackpad",
        "Clickpad",
        " Keyboard",
        " Laptop ",
        " LED ",
        " Thelio ",
    ];
    // Ipega's controllers can also be keyboards.
    name.starts_with("uinput-")
        || name.starts_with("Mouse ")
        || name.ends_with(" Pen")
        || name.ends_with(" Finger")
        || (!name.starts_with("PG-") && words.iter().any(|word| name.contains(word)))
}

/// Reads a list such as `0x046d/0xc216,0x2dc8/0x6012`, or `@` and the name of
/// a file with one.
fn parse_ids(text: &str) -> Vec<(u16, u16)> {
    let file = text
        .strip_prefix('@')
        .map(|path| std::fs::read_to_string(path).unwrap_or_default());
    let text = file.as_deref().unwrap_or(text);
    let mut numbers = text.split("0x").skip(1).map(|part| {
        let end = part.find(|c: char| !c.is_ascii_hexdigit());
        u16::from_str_radix(&part[..end.unwrap_or(part.len())], 16).unwrap_or(0)
    });
    std::iter::from_fn(|| Some((numbers.next()?, numbers.next()?))).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn info(vendor_id: u16, product_id: u16, product: &str) -> HidInfo {
        HidInfo {
            vendor_id,
            product_id,
            product: product.to_owned(),
            ..Default::default()
        }
    }

    #[test]
    fn keyboards_and_mice_are_ignored() {
        let is_ignored = |info: &HidInfo| is_ignored_with(info, |_| None);
        assert!(is_ignored(&info(0x046d, 0xc30a, "")));
        assert!(is_ignored(&info(1, 1, "Usb Keyboard Consumer Control")));
        assert!(is_ignored(&info(1, 1, "Wacom S Pen")));
        assert!(!is_ignored(&info(1, 1, "PG-9076 Keyboard")));
        assert!(!is_ignored(&info(0x2dc8, 0x6012, "Pad")));
    }

    #[test]
    fn steam_can_take_controllers() {
        let steam = |name: &str| match name {
            "SDL_GAMECONTROLLER_ALLOW_STEAM_VIRTUAL_GAMEPAD" => Some("1".to_owned()),
            "SDL_GAMECONTROLLER_IGNORE_DEVICES" => Some("0x2dc8/0x6012,0x045E/0x028E".to_owned()),
            _ => None,
        };
        let made_up = if cfg!(target_os = "macos") {
            info(0x045e, 0x028e, "x")
        } else {
            info(0x28de, 0x11ff, "x")
        };
        let is_virtual_ignored =
            |env: &dyn Fn(&str) -> Option<String>| is_ignored_with(&made_up, env);
        assert!(is_virtual_ignored(&|_| None));
        assert!(!is_virtual_ignored(&steam));
        let real = HidInfo {
            version: 1,
            ..info(0x045e, 0x028e, "x")
        };
        assert!(is_ignored_with(&real, steam));
        assert!(!is_ignored_with(&info(0x045e, 0x028f, "x"), steam));
        let except = |name: &str| name.ends_with("EXCEPT").then(|| "0x1/0x2".to_owned());
        assert!(!is_ignored_with(&info(1, 2, "x"), except));
        assert!(is_ignored_with(&info(1, 3, "x"), except));
        assert_eq!(parse_ids("0x1/0x2,0x3"), [(1, 2)]);
    }
}
