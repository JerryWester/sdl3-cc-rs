//! Drivers that read the reports of particular controllers, from SDL's
//! `src/joystick/hidapi`.

use std::io;
use std::time::Duration;

use crate::gamepad::Gamepad;
use crate::hid::{HidDevice, HidInfo, Source};
use crate::joystick::Joystick;
use crate::models;
use crate::types::{Battery, GamepadKind};

pub(crate) mod browser;
mod eightbitdo;
pub(crate) mod evdev;
mod flydigi;
mod gamecube;
pub(crate) mod generic;
mod luna;
mod playstation;
mod ps3;
mod shield;
pub(crate) mod sinput;
mod sixaxis;
mod stadia;
mod steam;
mod steam_deck;
mod steam_hori;
mod steam_triton;
pub(crate) mod switch;
mod xbox;
pub(crate) mod xinput;
mod zuiki;

/// What reads one open controller.
pub(crate) trait Driver: Send {
    /// A joystick with all the parts of this controller.
    fn joystick(&self) -> Joystick;

    /// Whether there is a controller. A dongle can be without one. A change
    /// ends `update` early, and is followed by a new `joystick`.
    fn is_connected(&self) -> bool {
        true
    }

    /// Whether the mapping from [`Start`] is one for all unknown controllers.
    fn guesses_mapping(&self) -> bool {
        false
    }

    /// Prepares a controller that has just been connected, before `joystick`.
    /// `player` counts from 0.
    fn open(&mut self, _device: &dyn HidDevice, _player: usize) {}

    /// Shows the player's number, which counts from 0.
    fn set_player(&mut self, _device: &dyn HidDevice, _player: usize) {}

    /// Tells one that can be half a gamepad whether it is.
    fn set_paired(&mut self, _is_paired: bool) {}

    /// The battery of one that is half a gamepad.
    fn battery(&self) -> Option<Battery> {
        None
    }

    /// Takes two halves apart. There are none in other drivers.
    fn take_halves(&mut self) -> Vec<Gamepad> {
        Vec::new()
    }

    /// Leaves the controller as other programs expect it.
    fn close(&mut self, _device: &dyn HidDevice) {}

    /// Reads all waiting reports, and does what has to be done from time to
    /// time. An error means that the controller is gone.
    fn update(
        &mut self,
        device: &dyn HidDevice,
        joystick: &mut Joystick,
        now: Duration,
    ) -> io::Result<()>;

    /// Other reports to send, before the one from `rumble`.
    fn take_reports(&mut self) -> Vec<Vec<u8>> {
        Vec::new()
    }

    /// A waiting report is replaced by a newer one if they have the same length
    /// and start with as many of the same bytes.
    fn report_header_length(&self) -> usize {
        1
    }

    /// The shortest time between two reports.
    fn rumble_interval(&self) -> Duration {
        Duration::ZERO
    }

    /// Whether reports are feature reports instead of output reports.
    fn rumbles_with_features(&self) -> bool {
        false
    }

    /// Called when the first sensor is turned on or the last one off.
    fn set_sensors_enabled(
        &mut self,
        _device: &dyn HidDevice,
        _is_enabled: bool,
    ) -> io::Result<()> {
        Ok(())
    }

    fn can_set_light(&self) -> bool {
        false
    }

    /// Sets the light to a color. Only called if there is one.
    fn set_light(&mut self, _device: &dyn HidDevice, _color: [u8; 3]) -> io::Result<()> {
        Err(io::ErrorKind::Unsupported.into())
    }

    /// Sends something that only this kind of controller understands.
    fn send_effect(&mut self, _device: &dyn HidDevice, _data: &[u8]) -> io::Result<()> {
        Err(io::ErrorKind::Unsupported.into())
    }

    fn can_rumble(&self) -> bool {
        false
    }

    fn can_rumble_triggers(&self) -> bool {
        false
    }

    /// The report that sets the motors, if there are any. An empty one means
    /// that the driver has sent it itself.
    fn rumble(&mut self, _low: u16, _high: u16) -> Option<Vec<u8>> {
        None
    }

    /// After what time the controller has to be told again to rumble.
    fn rumble_resend(&self) -> Duration {
        Duration::from_millis(2000)
    }

    /// The report that sets the motors in the triggers, if there are any.
    fn rumble_triggers(&mut self, _left: u16, _right: u16) -> Option<Vec<u8>> {
        None
    }
}

/// A driver that has found out what its controller can do.
pub(crate) struct Start {
    pub driver: Box<dyn Driver>,
    /// A better name than the controller has for itself.
    pub name: Option<&'static str>,
    pub serial: Option<String>,
    /// The family, if the ids don't tell it.
    pub kind: Option<GamepadKind>,
    /// Better vendor and product ids than the device has.
    pub ids: Option<(u16, u16)>,
    /// What the driver found out for the id, see `Guid::with_type`.
    pub guid_type: u8,
    /// Takes the place of the version in the id.
    pub guid_version: Option<u16>,
    /// The fields of a mapping, for a controller that SDL has none for.
    pub mapping: Option<String>,
}

type IsSupportedFn = fn(&HidInfo) -> bool;
/// `None` if the device turns out to be something else.
type StartFn = fn(&HidInfo, &dyn HidDevice) -> Option<Start>;

const DRIVERS: [(IsSupportedFn, StartFn); 17] = [
    (gamecube::is_supported, gamecube::start),
    (luna::is_supported, luna::start),
    (shield::is_supported, shield::start),
    (sixaxis::is_supported, sixaxis::start),
    (ps3::is_supported, ps3::start),
    (playstation::is_supported, playstation::start),
    (stadia::is_supported, stadia::start),
    (steam::is_supported, steam::start),
    (steam_hori::is_supported, steam_hori::start),
    (steam_deck::is_supported, steam_deck::start),
    (steam_triton::is_supported, steam_triton::start),
    (switch::is_supported, switch::start),
    (eightbitdo::is_supported, eightbitdo::start),
    (flydigi::is_supported, flydigi::start),
    (sinput::is_supported, sinput::start),
    (zuiki::is_supported, zuiki::start),
    (xbox::is_supported, xbox::start),
];

/// Whether one of the drivers may know this controller.
pub(crate) fn is_supported(info: &HidInfo) -> bool {
    info.source != Source::Hid || DRIVERS.iter().any(|(is_supported, _)| is_supported(info))
}

/// Finds the driver for a controller. `None` if it turns out that there is none.
pub(crate) fn start(info: &HidInfo, device: &dyn HidDevice) -> Option<Start> {
    match info.source {
        Source::Hid => {}
        Source::XInput(_) => return xinput::start(info, device),
        Source::DirectInput | Source::IoKit => return generic::start(info, device),
        Source::Evdev(_) => return evdev::start(info, device),
        Source::Browser(_) => return browser::start(info, device),
    }
    let mut drivers = DRIVERS
        .iter()
        .filter(|(is_supported, _)| is_supported(info));
    drivers.find_map(|(_, start)| start(info, device))
}

/// The kind of a known model, `None` for one that has to be asked.
fn known_kind(info: &HidInfo) -> Option<GamepadKind> {
    let known = models::find(info.vendor_id, info.product_id);
    known
        .map(|(kind, _)| kind)
        .filter(|kind| *kind != GamepadKind::Standard)
}

/// Vendors of controllers that can be asked whether they are for a
/// PlayStation. `HIDAPI_SupportsPlaystationDetection`.
const ASKED_VENDORS: [u16; 17] = [
    0x0079, // DragonRise
    0x0738, // Mad Catz
    0x0c12, // Zeroplus
    0x0e6f, // PDP
    0x0f0d, // Hori
    0x146b, // Nacon
    0x1b1c, // Corsair
    0x20bc, // ShanWan
    0x20d6, // PowerA
    0x24c6, // PowerA
    0x2563, // ShanWan
    0x2c22, // Qanba
    0x3285, // Nacon
    0x33df, // Mayflash
    0x3651, // CRKD
    0x3958, // Red Octane Games
    0x7545, // SZ-MYPOWER
];
const SAITEK_SIDE_PANEL: (u16, u16) = (0x0738, 0x2218);

/// Whether only the controller itself knows if it is for a PlayStation.
fn can_ask_for_playstation(info: &HidInfo) -> bool {
    ASKED_VENDORS.contains(&info.vendor_id)
        && (info.vendor_id, info.product_id) != SAITEK_SIDE_PANEL
}

/// Sends buttons, for each of which there are the byte, the bit and its number.
fn send_buttons(joystick: &mut Joystick, data: &[u8], buttons: &[(usize, u8, usize)]) {
    for &(byte, mask, button) in buttons {
        joystick.send_button(button, data[byte] & mask != 0);
    }
}

/// Sends the four sticks' axes, which have one byte each.
fn send_sticks(joystick: &mut Joystick, values: [u8; 4]) {
    for (axis, value) in values.into_iter().enumerate() {
        let value = if value == 0x7f { 0 } else { from_byte(value) };
        joystick.send_axis(axis, value);
    }
}

/// Stretches a byte to the range of an axis.
fn from_byte(value: u8) -> i16 {
    (i32::from(value) * 257 - 32768) as i16
}

/// The position of a finger from a controller that has the center at 0 and up
/// as positive.
fn touch_from_center(x: i16, y: i16, pressure: u16) -> [f32; 3] {
    let part = |value: f32| value / 65536.0 + 0.5;
    [
        part(x.into()),
        part(-f32::from(y)),
        f32::from(pressure) / 32768.0,
    ]
}

fn read_i16(data: &[u8], at: usize) -> i16 {
    i16::from_le_bytes([data[at], data[at + 1]])
}

fn read_u16(data: &[u8], at: usize) -> u16 {
    u16::from_le_bytes([data[at], data[at + 1]])
}

/// `HIDAPI_RemapVal`.
fn remap(value: f32, from: (f32, f32), to: (f32, f32)) -> f32 {
    to.0 + (to.1 - to.0) * (value - from.0) / (from.1 - from.0)
}

/// The directions of a hat that a report has as 0 to 7, clockwise from the top.
fn hat_from_clock(value: u8) -> u8 {
    use crate::joystick::hat::*;
    match value {
        0 => UP,
        1 => UP | RIGHT,
        2 => RIGHT,
        3 => RIGHT | DOWN,
        4 => DOWN,
        5 => DOWN | LEFT,
        6 => LEFT,
        7 => LEFT | UP,
        _ => CENTERED,
    }
}
