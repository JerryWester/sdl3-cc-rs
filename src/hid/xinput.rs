//! XInput, which reads Xbox controllers and those that behave like one.
//! Translated from SDL's `SDL_xinput.c` and `SDL_xinputjoystick.c`.
//!
//! Each of its controllers is made to look like a HID device. The reports are
//! described in `drivers::xinput`.

use std::io;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use windows_sys::Win32::Foundation::{ERROR_DEVICE_NOT_CONNECTED, ERROR_SUCCESS, HMODULE};
use windows_sys::Win32::System::LibraryLoader::{
    GetProcAddress, LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW,
};
use windows_sys::Win32::UI::Input::XboxController::{
    BATTERY_DEVTYPE_GAMEPAD, XINPUT_BATTERY_INFORMATION, XINPUT_CAPABILITIES, XINPUT_FLAG_GAMEPAD,
    XINPUT_GAMEPAD, XINPUT_STATE, XINPUT_VIBRATION, XUSER_MAX_COUNT,
};
use windows_sys::core::PCWSTR;
use windows_sys::w;

use super::{HidDevice, HidInfo, Source};
use crate::drivers::xinput::REPORT_LENGTH;

/// The ids for controllers that don't have any: Microsoft, and any controller
/// that uses its driver for the Xbox 360.
const VENDOR_MICROSOFT: u16 = 0x045e;
const XBOX360_XUSB: u16 = 0x02a1;

const PATH: &str = "XInput#";

const CAPS_WIRELESS: u16 = 0x0002;

/// Asking for the battery talks to the device, so it is not done each time.
const BATTERY_INTERVAL: Duration = Duration::from_secs(5);

/// What the undocumented `XInputGetCapabilitiesEx` gives.
#[repr(C)]
#[derive(Default)]
struct CapabilitiesEx {
    capabilities: XINPUT_CAPABILITIES,
    vendor_id: u16,
    product_id: u16,
    version: u16,
    unknown_1: u16,
    unknown_2: u32,
}

type GetState = unsafe extern "system" fn(u32, *mut XINPUT_STATE) -> u32;
type SetState = unsafe extern "system" fn(u32, *mut XINPUT_VIBRATION) -> u32;
type GetCapabilities = unsafe extern "system" fn(u32, u32, *mut XINPUT_CAPABILITIES) -> u32;
type GetCapabilitiesEx = unsafe extern "system" fn(u32, u32, u32, *mut CapabilitiesEx) -> u32;
type GetBattery = unsafe extern "system" fn(u32, u8, *mut XINPUT_BATTERY_INFORMATION) -> u32;

/// The functions of the newest XInput that Windows has. The library stays
/// loaded until the program ends.
pub(super) struct XInput {
    get_state: GetState,
    set_state: SetState,
    get_capabilities: GetCapabilities,
    get_capabilities_ex: Option<GetCapabilitiesEx>,
    get_battery: Option<GetBattery>,
}

/// Loads one of Windows' own libraries.
///
/// # Safety
///
/// The name has to end with a zero.
pub(super) unsafe fn system_library(name: PCWSTR) -> Option<HMODULE> {
    // SAFETY: The caller promises that the name is fine.
    let library =
        unsafe { LoadLibraryExW(name, std::ptr::null_mut(), LOAD_LIBRARY_SEARCH_SYSTEM32) };
    (!library.is_null()).then_some(library)
}

/// Finds a function by its name, which has to end with a zero, or its number.
///
/// # Safety
///
/// `F` has to be the type of a pointer to this function.
pub(super) unsafe fn function<F: Copy>(library: HMODULE, name: *const u8) -> Option<F> {
    const { assert!(size_of::<F>() == size_of::<unsafe extern "system" fn() -> isize>()) };
    // SAFETY: The library is loaded, and the name is one as documented.
    let function = unsafe { GetProcAddress(library, name) }?;
    // SAFETY: The caller promises that this is the type.
    Some(unsafe { std::mem::transmute_copy(&function) })
}

impl XInput {
    pub fn load() -> Option<Self> {
        let names = [
            w!("xinput1_4.dll"),
            w!("xinput1_3.dll"),
            w!("xinput9_1_0.dll"),
        ];
        // SAFETY: The names end with a zero.
        let library = names
            .into_iter()
            .find_map(|name| unsafe { system_library(name) });
        let Some(library) = library else {
            log::warn!("Windows has no XInput, so Xbox controllers won't work");
            return None;
        };
        let ordinal = |number: usize| std::ptr::without_provenance::<u8>(number);
        // SAFETY: The types are those of xinput.h. The numbers are functions
        // without a name: 100 is XInputGetStateEx, which also has Guide, and
        // 108 is XInputGetCapabilitiesEx.
        unsafe {
            Some(Self {
                get_state: function(library, ordinal(100))
                    .or_else(|| function(library, c"XInputGetState".as_ptr().cast()))?,
                set_state: function(library, c"XInputSetState".as_ptr().cast())?,
                get_capabilities: function(library, c"XInputGetCapabilities".as_ptr().cast())?,
                get_capabilities_ex: function(library, ordinal(108)),
                get_battery: function(library, c"XInputGetBatteryInformation".as_ptr().cast()),
            })
        }
    }

    /// The controllers that are connected. XInput has at most four.
    pub fn enumerate(&self) -> impl Iterator<Item = HidInfo> + '_ {
        (0..XUSER_MAX_COUNT).filter_map(|user| {
            let mut capabilities = XINPUT_CAPABILITIES::default();
            // SAFETY: The pointer is valid.
            let result =
                unsafe { (self.get_capabilities)(user, XINPUT_FLAG_GAMEPAD, &mut capabilities) };
            let subtype = capabilities.SubType;
            if result != ERROR_SUCCESS || subtype == 0 {
                return None;
            }
            let (vendor_id, product_id, version) = self.ids(user);
            Some(HidInfo {
                path: format!("{PATH}{user}"),
                vendor_id,
                product_id,
                version,
                product: format!("XInput {} #{}", subtype_name(subtype), user + 1),
                source: Source::XInput(subtype),
                ..Default::default()
            })
        })
    }

    /// `GetXInputDeviceInfo`.
    fn ids(&self, user: u32) -> (u16, u16, u16) {
        let mut found = CapabilitiesEx::default();
        let result = self.get_capabilities_ex.map(|get| {
            // SAFETY: The pointer is valid. The first parameter has to be 1.
            unsafe { get(1, user, 0, &mut found) }
        });
        if result != Some(ERROR_SUCCESS) {
            return (VENDOR_MICROSOFT, XBOX360_XUSB, 0);
        }
        let is_wireless = found.capabilities.Flags & CAPS_WIRELESS != 0;
        if found.product_id == 0 && is_wireless {
            return (VENDOR_MICROSOFT, XBOX360_XUSB, found.version);
        }
        (found.vendor_id, found.product_id, found.version)
    }
}

/// `GetXInputName`.
fn subtype_name(subtype: u8) -> &'static str {
    match subtype {
        0x01 => "Controller",
        0x02 => "Wheel",
        0x03 => "ArcadeStick",
        0x04 => "FlightStick",
        0x05 => "DancePad",
        0x06 | 0x07 | 0x0b => "Guitar",
        0x08 => "DrumKit",
        0x13 => "ArcadePad",
        _ => "Device",
    }
}

/// The number of the controller with this path, if it is one of XInput's.
pub(super) fn user_of_path(path: &str) -> Option<u32> {
    path.strip_prefix(PATH)?.parse().ok()
}

#[derive(Default)]
struct Last {
    /// The number of the last state. It changes when the state does.
    packet: u32,
    battery: [u8; 2],
    battery_time: Option<Instant>,
}

pub(super) struct XInputDevice {
    xinput: Arc<XInput>,
    user: u32,
    last: Mutex<Last>,
}

impl XInputDevice {
    pub fn new(xinput: Arc<XInput>, user: u32) -> Self {
        Self {
            xinput,
            user,
            last: Mutex::default(),
        }
    }
}

impl HidDevice for XInputDevice {
    /// `SDL_XINPUT_JoystickUpdate`. This never waits.
    fn read(&self, data: &mut [u8], _: Duration) -> io::Result<usize> {
        let mut state = XINPUT_STATE::default();
        // SAFETY: The pointer is valid.
        let result = unsafe { (self.xinput.get_state)(self.user, &mut state) };
        match result {
            ERROR_SUCCESS => {}
            // The next look for devices removes it, if it stays like this.
            ERROR_DEVICE_NOT_CONNECTED => return Ok(0),
            _ => return Err(io::Error::from_raw_os_error(result as i32)),
        }
        let mut last = self.last.lock().unwrap_or_else(PoisonError::into_inner);
        if state.dwPacketNumber == 0 || state.dwPacketNumber == last.packet {
            return Ok(0);
        }
        last.packet = state.dwPacketNumber;
        if let Some(get_battery) = self.xinput.get_battery
            && last
                .battery_time
                .is_none_or(|time| time.elapsed() >= BATTERY_INTERVAL)
        {
            let mut battery = XINPUT_BATTERY_INFORMATION::default();
            // SAFETY: The pointer is valid.
            let result = unsafe { get_battery(self.user, BATTERY_DEVTYPE_GAMEPAD, &mut battery) };
            if result == ERROR_SUCCESS {
                last.battery = [battery.BatteryType, battery.BatteryLevel];
            }
            last.battery_time = Some(Instant::now());
        }
        let report = report(&state.Gamepad, last.battery);
        let Some(data) = data.get_mut(..REPORT_LENGTH) else {
            return Err(io::ErrorKind::InvalidInput.into());
        };
        data.copy_from_slice(&report);
        Ok(REPORT_LENGTH)
    }

    fn write(&self, data: &[u8]) -> io::Result<()> {
        let &[0, a, b, c, d] = data else {
            return Err(io::ErrorKind::InvalidInput.into());
        };
        let mut vibration = XINPUT_VIBRATION {
            wLeftMotorSpeed: u16::from_le_bytes([a, b]),
            wRightMotorSpeed: u16::from_le_bytes([c, d]),
        };
        // SAFETY: The pointer is valid.
        match unsafe { (self.xinput.set_state)(self.user, &mut vibration) } {
            ERROR_SUCCESS => Ok(()),
            result => Err(io::Error::from_raw_os_error(result as i32)),
        }
    }

    fn feature_report(&self, _: &mut [u8]) -> io::Result<usize> {
        Err(io::ErrorKind::Unsupported.into())
    }
}

fn report(gamepad: &XINPUT_GAMEPAD, battery: [u8; 2]) -> [u8; REPORT_LENGTH] {
    let mut report = [0; REPORT_LENGTH];
    report[..2].copy_from_slice(&gamepad.wButtons.to_le_bytes());
    report[2] = gamepad.bLeftTrigger;
    report[3] = gamepad.bRightTrigger;
    let sticks = [
        gamepad.sThumbLX,
        gamepad.sThumbLY,
        gamepad.sThumbRX,
        gamepad.sThumbRY,
    ];
    for (bytes, stick) in report[4..12].chunks_mut(2).zip(sticks) {
        bytes.copy_from_slice(&stick.to_le_bytes());
    }
    report[12..].copy_from_slice(&battery);
    report
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn works_without_a_controller() {
        let Some(xinput) = XInput::load() else {
            return;
        };
        for info in xinput.enumerate() {
            assert!(user_of_path(&info.path).is_some(), "{info:?}");
        }
        // There is no such controller.
        let device = XInputDevice::new(Arc::new(xinput), XUSER_MAX_COUNT);
        let mut data = [0; REPORT_LENGTH];
        assert!(!matches!(device.read(&mut data, Duration::ZERO), Ok(1..)));
        assert!(device.write(&[0; 5]).is_err());
        assert!(device.write(&[0; 4]).is_err());
    }

    #[test]
    fn paths_and_reports() {
        assert_eq!(user_of_path("XInput#3"), Some(3));
        assert_eq!(user_of_path(r"\\?\hid#x"), None);
        let gamepad = XINPUT_GAMEPAD {
            wButtons: 0x1002,
            bLeftTrigger: 3,
            bRightTrigger: 4,
            sThumbLX: 0x0605,
            sThumbLY: 0x0807,
            sThumbRX: 0x0a09,
            sThumbRY: 0x0c0b,
        };
        let expected = [2, 0x10, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14];
        assert_eq!(report(&gamepad, [13, 14]), expected);
    }
}
