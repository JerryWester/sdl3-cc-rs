//! Drivers that read the reports of particular controllers, from SDL's
//! `src/joystick/hidapi`.

use std::io;
use std::time::Duration;

use crate::hid::{HidDevice, HidInfo, Source};
use crate::joystick::Joystick;

mod eightbitdo;
pub(crate) mod generic;
mod steam_triton;
pub(crate) mod xinput;

/// What reads one open controller.
pub(crate) trait Driver: Send {
    /// A joystick with all the parts of this controller.
    fn joystick(&self) -> Joystick;

    /// Whether there is a controller. A dongle can be without one. A change
    /// ends `update` early, and is followed by a new `joystick`.
    fn is_connected(&self) -> bool {
        true
    }

    /// Does what has to be done from time to time.
    fn maintain(&mut self, _device: &dyn HidDevice, _now: Duration) {}

    /// Reads all waiting reports. An error means that the controller is gone.
    fn update(&mut self, device: &dyn HidDevice, joystick: &mut Joystick) -> io::Result<()>;

    /// Called when the first sensor is turned on or the last one off.
    fn set_sensors_enabled(
        &mut self,
        _device: &dyn HidDevice,
        _is_enabled: bool,
    ) -> io::Result<()> {
        Ok(())
    }

    fn can_rumble(&self) -> bool {
        false
    }

    fn can_rumble_triggers(&self) -> bool {
        false
    }

    /// The report that sets the motors, if there are any.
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
}

type IsSupportedFn = fn(&HidInfo) -> bool;
pub(crate) type StartFn = fn(&HidInfo, &dyn HidDevice) -> Start;

/// The driver for a controller, if one of them knows it.
pub(crate) fn find(info: &HidInfo) -> Option<StartFn> {
    match info.source {
        Source::Hid => {}
        Source::XInput(_) => return Some(xinput::start),
        Source::DirectInput => return Some(generic::start),
    }
    let drivers: [(IsSupportedFn, StartFn); 2] = [
        (eightbitdo::is_supported, eightbitdo::start),
        (steam_triton::is_supported, steam_triton::start),
    ];
    let mut drivers = drivers.into_iter();
    drivers
        .find(|(is_supported, _)| is_supported(info))
        .map(|(_, start)| start)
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
