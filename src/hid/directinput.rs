//! DirectInput, which reads all controllers that have neither a driver in this
//! crate nor XInput. Translated from SDL's `SDL_dinputjoystick.c`.
//!
//! SDL's mappings for these controllers count their parts as DirectInput does.
//! Each of its controllers is made to look like a HID device. The reports are
//! described in `drivers::generic`.

use std::collections::VecDeque;
use std::ffi::c_void;
use std::io;
use std::path::Path;
use std::ptr::{NonNull, null, null_mut};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::thread;
use std::time::Duration;

use windows_sys::Win32::Devices::HumanInterfaceDevice::*;
use windows_sys::Win32::Foundation::{HMODULE, HWND};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DestroyWindow, HWND_MESSAGE, IsWindow,
};
use windows_sys::core::{BOOL, GUID, HRESULT};
use windows_sys::w;

use super::windows::from_wide;
use super::xinput::{function, system_library};
use super::{HidDevice, HidInfo, Source};
use crate::drivers::generic::{
    FEATURE_LENGTH, FEATURE_PARTS, PART_AXIS, PART_BUTTON, PART_HAT, REPORT_LENGTH,
};
use crate::models;
use crate::types::GamepadKind;

const PATH: &str = "DirectInput#";

const IID_IDIRECTINPUT8W: GUID = GUID::from_u128(0xbf798031_483a_4da2_aa99_5d64ed369700);

const STEAM_VIRTUAL_GAMEPAD: (u16, u16) = (0x28de, 0x11ff);

// The properties of dinput.h, which has numbers in place of pointers.
const PROPERTY_BUFFER_SIZE: usize = 1;
const PROPERTY_RANGE: usize = 4;
const PROPERTY_DEAD_ZONE: usize = 5;
const PROPERTY_AUTO_CENTER: usize = 9;
const PROPERTY_GUID_AND_PATH: usize = 12;
const PROPERTY_PRODUCT_NAME: usize = 14;
const PROPERTY_IDS: usize = 24;

const AUTO_CENTER_ON: u32 = 1;

/// In a data format: it is fine if the controller lacks this part.
const OPTIONAL: u32 = 0x8000_0000;

/// How many changes DirectInput keeps between two updates.
const QUEUE_LENGTH: usize = 128;

const MAX_SLIDERS: usize = 2;
const MAX_HATS: usize = 4;
const MAX_BUTTONS: usize = 128;

/// The state of a controller, as the data format below describes it. It is the
/// first part of `DIJOYSTATE2`.
#[repr(C)]
#[derive(Clone, Copy)]
struct State {
    /// X, Y, Z, their rotations, and two sliders.
    axes: [i32; 8],
    hats: [u32; MAX_HATS],
    buttons: [u8; MAX_BUTTONS],
}

const HATS_OFFSET: usize = size_of::<[i32; 8]>();
const BUTTONS_OFFSET: usize = HATS_OFFSET + size_of::<[u32; MAX_HATS]>();

/// Where a part is in [`State`].
fn hat_offset(index: usize) -> usize {
    HATS_OFFSET + index * size_of::<u32>()
}

// The interfaces. Methods that aren't used are only placeholders.

#[repr(C)]
struct UnknownVtbl {
    _unused: [usize; 2],
    release: unsafe extern "system" fn(*mut c_void) -> u32,
}

type EnumDevices = unsafe extern "system" fn(*mut DIDEVICEINSTANCEW, *mut c_void) -> BOOL;
type EnumObjects = unsafe extern "system" fn(*mut DIDEVICEOBJECTINSTANCEW, *mut c_void) -> BOOL;

#[repr(C)]
struct DirectInputVtbl {
    _unknown: UnknownVtbl,
    create_device: unsafe extern "system" fn(
        *mut c_void,
        *const GUID,
        *mut *mut c_void,
        *mut c_void,
    ) -> HRESULT,
    enum_devices:
        unsafe extern "system" fn(*mut c_void, u32, EnumDevices, *mut c_void, u32) -> HRESULT,
}

#[repr(C)]
struct DeviceVtbl {
    _unknown: UnknownVtbl,
    get_capabilities: unsafe extern "system" fn(*mut c_void, *mut DIDEVCAPS) -> HRESULT,
    enum_objects: unsafe extern "system" fn(*mut c_void, EnumObjects, *mut c_void, u32) -> HRESULT,
    get_property: unsafe extern "system" fn(*mut c_void, *const GUID, *mut DIPROPHEADER) -> HRESULT,
    set_property:
        unsafe extern "system" fn(*mut c_void, *const GUID, *const DIPROPHEADER) -> HRESULT,
    acquire: unsafe extern "system" fn(*mut c_void) -> HRESULT,
    unacquire: unsafe extern "system" fn(*mut c_void) -> HRESULT,
    get_device_state: unsafe extern "system" fn(*mut c_void, u32, *mut c_void) -> HRESULT,
    get_device_data: unsafe extern "system" fn(
        *mut c_void,
        u32,
        *mut DIDEVICEOBJECTDATA,
        *mut u32,
        u32,
    ) -> HRESULT,
    set_data_format: unsafe extern "system" fn(*mut c_void, *const DIDATAFORMAT) -> HRESULT,
    _set_event_notification: usize,
    set_cooperative_level: unsafe extern "system" fn(*mut c_void, HWND, u32) -> HRESULT,
    _unused_1: [usize; 4],
    create_effect: unsafe extern "system" fn(
        *mut c_void,
        *const GUID,
        *const DIEFFECT,
        *mut *mut c_void,
        *mut c_void,
    ) -> HRESULT,
    _unused_2: [usize; 3],
    send_force_feedback_command: unsafe extern "system" fn(*mut c_void, u32) -> HRESULT,
    _unused_3: [usize; 2],
    poll: unsafe extern "system" fn(*mut c_void) -> HRESULT,
}

#[repr(C)]
struct EffectVtbl {
    _unknown: UnknownVtbl,
    _unused_1: [usize; 3],
    set_parameters: unsafe extern "system" fn(*mut c_void, *const DIEFFECT, u32) -> HRESULT,
    start: unsafe extern "system" fn(*mut c_void, u32, u32) -> HRESULT,
    _unused_2: [usize; 3],
    unload: unsafe extern "system" fn(*mut c_void) -> HRESULT,
}

/// An object of DirectInput whose methods are in `V`.
struct Com<V>(NonNull<*const V>);

// SAFETY: DirectInput's objects can be used from any thread, also at the same
// time.
unsafe impl<V> Send for Com<V> {}
// SAFETY: As above.
unsafe impl<V> Sync for Com<V> {}

impl<V> Com<V> {
    /// # Safety
    ///
    /// The object has to have the methods of `V`, and its reference is taken.
    unsafe fn new(object: *mut c_void) -> Option<Self> {
        NonNull::new(object.cast()).map(Self)
    }

    fn methods(&self) -> &V {
        // SAFETY: The object lives as long as this does.
        unsafe { &**self.0.as_ptr() }
    }

    fn this(&self) -> *mut c_void {
        self.0.as_ptr().cast()
    }
}

impl<V> Drop for Com<V> {
    fn drop(&mut self) {
        // SAFETY: All objects start with these methods. The object isn't used
        // anymore.
        unsafe {
            let methods = *self.0.as_ptr().cast::<*const UnknownVtbl>();
            ((*methods).release)(self.this());
        }
    }
}

fn check(function: &str, result: HRESULT) -> io::Result<HRESULT> {
    if result >= 0 {
        Ok(result)
    } else {
        Err(io::Error::other(format!(
            "{function} failed with {result:#010x}"
        )))
    }
}

/// Whether the controller has to be acquired (again) before a call can work.
fn is_not_acquired(result: HRESULT) -> bool {
    [
        DIERR_INPUTLOST,
        DIERR_NOTACQUIRED,
        DIERR_NOTEXCLUSIVEACQUIRED,
    ]
    .contains(&result)
}

fn property_header(size: usize, object: Option<u32>) -> DIPROPHEADER {
    DIPROPHEADER {
        dwSize: size as u32,
        dwHeaderSize: size_of::<DIPROPHEADER>() as u32,
        dwObj: object.unwrap_or(0),
        dwHow: if object.is_some() {
            DIPH_BYID
        } else {
            DIPH_DEVICE
        },
    }
}

fn property_name(number: usize) -> *const GUID {
    std::ptr::without_provenance(number)
}

type Device = Com<DeviceVtbl>;

impl Device {
    /// Reads a text or path. Both properties end with one.
    fn text(&self, property: usize) -> io::Result<String> {
        const LEN: usize = 260;
        let path_size = size_of::<DIPROPGUIDANDPATH>();
        let text = if property == PROPERTY_GUID_AND_PATH {
            let mut data = DIPROPGUIDANDPATH {
                diph: property_header(path_size, None),
                guidClass: GUID::from_u128(0),
                wszPath: [0; LEN],
            };
            // SAFETY: The property has this type.
            let result = unsafe {
                (self.methods().get_property)(
                    self.this(),
                    property_name(property),
                    (&raw mut data).cast(),
                )
            };
            check("GetProperty", result)?;
            data.wszPath
        } else {
            let mut data = DIPROPSTRING {
                diph: property_header(size_of::<DIPROPSTRING>(), None),
                wsz: [0; LEN],
            };
            // SAFETY: The property has this type.
            let result = unsafe {
                (self.methods().get_property)(
                    self.this(),
                    property_name(property),
                    (&raw mut data).cast(),
                )
            };
            check("GetProperty", result)?;
            data.wsz
        };
        Ok(from_wide(&text))
    }

    fn number(&self, property: usize) -> io::Result<u32> {
        let mut data = DIPROPDWORD {
            diph: property_header(size_of::<DIPROPDWORD>(), None),
            dwData: 0,
        };
        // SAFETY: The properties that are read like this have this type.
        let result = unsafe {
            (self.methods().get_property)(
                self.this(),
                property_name(property),
                (&raw mut data).cast(),
            )
        };
        check("GetProperty", result)?;
        Ok(data.dwData)
    }

    /// The vendor and product.
    fn ids(&self) -> io::Result<(u16, u16)> {
        let ids = self.number(PROPERTY_IDS)?;
        Ok((ids as u16, (ids >> 16) as u16))
    }

    fn set_number(&self, property: usize, object: Option<u32>, value: u32) -> HRESULT {
        let data = DIPROPDWORD {
            diph: property_header(size_of::<DIPROPDWORD>(), object),
            dwData: value,
        };
        // SAFETY: The properties that are set like this have this type.
        unsafe {
            (self.methods().set_property)(
                self.this(),
                property_name(property),
                (&raw const data).cast(),
            )
        }
    }

    fn set_full_range(&self, object: u32) -> HRESULT {
        let data = DIPROPRANGE {
            diph: property_header(size_of::<DIPROPRANGE>(), Some(object)),
            lMin: i16::MIN.into(),
            lMax: i16::MAX.into(),
        };
        // SAFETY: The property has this type.
        unsafe {
            (self.methods().set_property)(
                self.this(),
                property_name(PROPERTY_RANGE),
                (&raw const data).cast(),
            )
        }
    }

    fn acquire(&self) -> HRESULT {
        // SAFETY: The object is valid, here and below.
        unsafe { (self.methods().acquire)(self.this()) }
    }

    /// Calls something, and once more if the controller has to be acquired.
    fn retry(&self, call: impl Fn() -> HRESULT) -> HRESULT {
        let result = call();
        if !is_not_acquired(result) {
            return result;
        }
        match self.acquire() {
            0.. => call(),
            failure => failure,
        }
    }

    fn poll(&self) {
        // Many controllers don't need this and say so.
        // SAFETY: The object is valid.
        self.retry(|| unsafe { (self.methods().poll)(self.this()) });
    }

    fn send_command(&self, command: u32) -> HRESULT {
        // SAFETY: The object is valid.
        self.retry(|| unsafe { (self.methods().send_force_feedback_command)(self.this(), command) })
    }

    fn set_data_format(&self) -> HRESULT {
        let axes = [
            GUID_XAxis,
            GUID_YAxis,
            GUID_ZAxis,
            GUID_RxAxis,
            GUID_RyAxis,
            GUID_RzAxis,
            GUID_Slider,
            GUID_Slider,
        ];
        let object = |guid: *const GUID, offset: usize, kind: u32, flags: u32| DIOBJECTDATAFORMAT {
            pguid: guid,
            dwOfs: offset as u32,
            dwType: OPTIONAL | kind | DIDFT_ANYINSTANCE,
            dwFlags: flags,
        };
        let mut objects = Vec::new();
        for (index, axis) in axes.iter().enumerate() {
            objects.push(object(axis, index * 4, DIDFT_AXIS, DIDOI_ASPECTPOSITION));
        }
        for index in 0..MAX_HATS {
            objects.push(object(&GUID_POV, hat_offset(index), DIDFT_POV, 0));
        }
        for index in 0..MAX_BUTTONS {
            objects.push(object(null(), BUTTONS_OFFSET + index, DIDFT_BUTTON, 0));
        }
        let format = DIDATAFORMAT {
            dwSize: size_of::<DIDATAFORMAT>() as u32,
            dwObjSize: size_of::<DIOBJECTDATAFORMAT>() as u32,
            dwFlags: DIDF_ABSAXIS,
            dwDataSize: size_of::<State>() as u32,
            dwNumObjs: objects.len() as u32,
            rgodf: objects.as_mut_ptr(),
        };
        // SAFETY: DirectInput copies the format, whose pointers are all valid.
        unsafe { (self.methods().set_data_format)(self.this(), &format) }
    }
}

/// A part of a controller.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Part {
    kind: u8,
    /// Its number among those of its kind.
    index: u8,
    /// Where it is in [`State`].
    offset: usize,
}

struct Finder<'a> {
    device: &'a Device,
    parts: Vec<Part>,
    sliders: usize,
}

/// `EnumDevObjectsCallback`.
unsafe extern "system" fn on_part(
    object: *mut DIDEVICEOBJECTINSTANCEW,
    context: *mut c_void,
) -> BOOL {
    // SAFETY: DirectInput gives a valid object, and `find_parts` the context.
    let (object, finder) = unsafe { (&*object, &mut *context.cast::<Finder>()) };
    let count = |kind| finder.parts.iter().filter(|part| part.kind == kind).count();
    let (kind, offset) = if object.dwType & DIDFT_BUTTON != 0 {
        let index = count(PART_BUTTON);
        if index >= MAX_BUTTONS {
            return 1;
        }
        (PART_BUTTON, BUTTONS_OFFSET + index)
    } else if object.dwType & DIDFT_POV != 0 {
        let index = count(PART_HAT);
        if index >= MAX_HATS {
            return 1;
        }
        (PART_HAT, hat_offset(index))
    } else if object.dwType & DIDFT_AXIS != 0 {
        let axes = [
            GUID_XAxis,
            GUID_YAxis,
            GUID_ZAxis,
            GUID_RxAxis,
            GUID_RyAxis,
            GUID_RzAxis,
        ];
        let is_same = |a: &GUID, b: &GUID| {
            (a.data1, a.data2, a.data3, a.data4) == (b.data1, b.data2, b.data3, b.data4)
        };
        let index = match axes.iter().position(|axis| is_same(axis, &object.guidType)) {
            Some(index) => index,
            None if is_same(&object.guidType, &GUID_Slider) && finder.sliders < MAX_SLIDERS => {
                finder.sliders += 1;
                axes.len() + finder.sliders - 1
            }
            // Nothing that is known.
            None => return 1,
        };
        let device = finder.device;
        if device.set_full_range(object.dwType) < 0
            || device.set_number(PROPERTY_DEAD_ZONE, Some(object.dwType), 0) < 0
        {
            return 1;
        }
        (PART_AXIS, index * 4)
    } else {
        return 1;
    };
    finder.parts.push(Part {
        kind,
        index: 0,
        offset,
    });
    1
}

fn find_parts(device: &Device) -> Vec<Part> {
    let mut finder = Finder {
        device,
        parts: Vec::new(),
        sliders: 0,
    };
    // SAFETY: The context fits the callback and lives until the call is over.
    unsafe {
        (device.methods().enum_objects)(
            device.this(),
            on_part,
            (&raw mut finder).cast(),
            DIDFT_BUTTON | DIDFT_AXIS | DIDFT_POV,
        );
    }
    number_parts(finder.parts)
}

/// Puts the parts in order. `SortDevObjects`.
fn number_parts(mut parts: Vec<Part>) -> Vec<Part> {
    parts.sort_by_key(|part| part.offset);
    let mut counts = [0; 3];
    for part in &mut parts {
        let count = &mut counts[usize::from(part.kind)];
        part.index = *count;
        *count += 1;
    }
    parts
}

type Create =
    unsafe extern "system" fn(HMODULE, u32, *const GUID, *mut *mut c_void, *mut c_void) -> HRESULT;

/// A hidden window, which DirectInput wants for each controller.
struct Window(HWND);

// SAFETY: The handle can be used from any thread.
unsafe impl Send for Window {}

impl Window {
    fn get(&mut self) -> io::Result<HWND> {
        // The window is gone if the thread that has made it is.
        // SAFETY: Any handle is allowed.
        if self.0.is_null() || unsafe { IsWindow(self.0) } == 0 {
            // SAFETY: The class is one of Windows' own, and the rest can be
            // null.
            self.0 = unsafe {
                CreateWindowExW(
                    0,
                    w!("STATIC"),
                    null(),
                    0,
                    0,
                    0,
                    0,
                    0,
                    HWND_MESSAGE,
                    null_mut(),
                    GetModuleHandleW(null()),
                    null(),
                )
            };
            if self.0.is_null() {
                return Err(io::Error::last_os_error());
            }
        }
        Ok(self.0)
    }
}

impl Drop for Window {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // On another thread this fails, and the window goes with its own.
            // SAFETY: No controller uses the window anymore.
            unsafe { DestroyWindow(self.0) };
        }
    }
}

pub(super) struct DirectInput {
    object: Com<DirectInputVtbl>,
    window: Mutex<Window>,
    /// The paths of the controllers from the last look, and their ids.
    instances: Mutex<Vec<(String, GUID)>>,
    can_ask_for_force: bool,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Collects the ids of all HID devices.
unsafe extern "system" fn on_device(device: *mut DIDEVICEINSTANCEW, context: *mut c_void) -> BOOL {
    // SAFETY: DirectInput gives a valid device, and `enumerate` the context.
    let (device, found) = unsafe { (&*device, &mut *context.cast::<Vec<GUID>>()) };
    if device.dwDevType & DIDEVTYPE_HID != 0 {
        found.push(device.guidInstance);
    }
    1
}

/// Whether there is a 64-bit driver for cheap controllers that crashes the
/// program when it is asked for force feedback. `WIN_HasBrokenEZFRD64DLL`.
fn has_broken_driver() -> bool {
    let has_file = |directory: &str| {
        let entries = std::fs::read_dir(Path::new(directory))
            .into_iter()
            .flatten();
        entries
            .flatten()
            .any(|entry| entry.path().join("EZFRD64.DLL").exists())
    };
    cfg!(target_pointer_width = "64")
        && ["C:/Windows/USB_Vibration", "C:/Windows/USB Vibration"]
            .into_iter()
            .any(has_file)
}

impl DirectInput {
    pub fn load() -> Option<Self> {
        // SAFETY: The names end with a zero, and the type is that of dinput.h.
        let create: Option<Create> = unsafe {
            system_library(w!("dinput8.dll"))
                .and_then(|library| function(library, c"DirectInput8Create".as_ptr().cast()))
        };
        let Some(create) = create else {
            log::warn!("Windows has no DirectInput, so some controllers won't work");
            return None;
        };
        let mut object = null_mut();
        // SAFETY: All pointers are valid or may be null.
        let result = unsafe {
            create(
                GetModuleHandleW(null()),
                DIRECTINPUT_VERSION,
                &IID_IDIRECTINPUT8W,
                &mut object,
                null_mut(),
            )
        };
        if let Err(err) = check("DirectInput8Create", result) {
            log::warn!("some controllers won't work: {err}");
            return None;
        }
        let can_ask_for_force = !has_broken_driver();
        if !can_ask_for_force {
            log::warn!("EZFRD64.DLL is broken, so some controllers won't rumble");
        }
        Some(Self {
            // SAFETY: This is the interface that was asked for.
            object: unsafe { Com::new(object) }?,
            window: Mutex::new(Window(null_mut())),
            instances: Mutex::default(),
            can_ask_for_force,
        })
    }

    fn create_device(&self, instance: &GUID) -> io::Result<Device> {
        let mut device = null_mut();
        // SAFETY: All pointers are valid or may be null.
        let result = unsafe {
            (self.object.methods().create_device)(
                self.object.this(),
                instance,
                &mut device,
                null_mut(),
            )
        };
        check("CreateDevice", result)?;
        // SAFETY: This interface is what the method makes.
        unsafe { Com::new(device) }.ok_or_else(|| io::ErrorKind::NotFound.into())
    }

    /// The controllers that are connected. `hid` has the devices that are
    /// known from elsewhere, for their names.
    pub fn enumerate(&self, hid: &[HidInfo], has_xinput: bool) -> Vec<HidInfo> {
        let mut found: Vec<GUID> = Vec::new();
        // SAFETY: The context fits the callback and lives until the call is
        // over.
        let result = unsafe {
            (self.object.methods().enum_devices)(
                self.object.this(),
                DI8DEVCLASS_GAMECTRL,
                on_device,
                (&raw mut found).cast(),
                DIEDFL_ATTACHEDONLY,
            )
        };
        if let Err(err) = check("EnumDevices", result) {
            log::warn!("could not look for some gamepads: {err}");
        }
        let mut instances = Vec::new();
        let mut infos = Vec::new();
        for instance in found {
            match self.describe(&instance, hid) {
                Ok(info) if has_xinput && is_xinput(&info) => {}
                Ok(info) => {
                    instances.push((info.path.clone(), instance));
                    infos.push(info);
                }
                Err(err) => log::debug!("skipped a gamepad: {err}"),
            }
        }
        *lock(&self.instances) = instances;
        infos
    }

    fn describe(&self, instance: &GUID, hid: &[HidInfo]) -> io::Result<HidInfo> {
        let device = self.create_device(instance)?;
        let path = device.text(PROPERTY_GUID_AND_PATH)?;
        let (vendor_id, product_id) = device.ids()?;
        let known = hid
            .iter()
            .find(|info| info.path.eq_ignore_ascii_case(&path));
        let mut info = known.cloned().unwrap_or_default();
        info.path = format!("{PATH}{}", path.to_ascii_uppercase());
        (info.vendor_id, info.product_id) = (vendor_id, product_id);
        // DirectInput doesn't tell this, so SDL's mappings don't have it.
        info.version = 0;
        info.source = Source::DirectInput;
        if info.product.is_empty() {
            info.manufacturer.clear();
            info.product = device.text(PROPERTY_PRODUCT_NAME)?;
        }
        Ok(info)
    }

    /// The id of the controller with this path, if it was found here.
    pub fn instance_of_path(&self, path: &str) -> Option<GUID> {
        let instances = lock(&self.instances);
        let mut instances = instances.iter();
        instances.find(|(p, _)| p == path).map(|(_, guid)| *guid)
    }
}

/// `SDL_IsXInputDevice`.
fn is_xinput(info: &HidInfo) -> bool {
    let ids = (info.vendor_id, info.product_id);
    let kind = models::find(ids.0, ids.1).map(|(kind, _)| kind);
    info.path.contains("IG_")
        || matches!(kind, Some(GamepadKind::Xbox360 | GamepadKind::XboxOne))
        || ids == STEAM_VIRTUAL_GAMEPAD
}

/// What has been read and not been told yet.
#[derive(Default)]
struct Queue {
    changes: VecDeque<[u8; REPORT_LENGTH]>,
    /// Whether the last read has told all of them.
    is_told: bool,
    had_first: bool,
}

pub(super) struct DirectInputDevice {
    effect: Mutex<Option<Com<EffectVtbl>>>,
    device: Device,
    parts: Vec<Part>,
    is_buffered: bool,
    has_force: bool,
    queue: Mutex<Queue>,
    /// This has to stay until all of the above is gone.
    _directinput: Arc<DirectInput>,
}

impl DirectInputDevice {
    /// `SDL_DINPUT_JoystickOpen`.
    pub fn open(directinput: Arc<DirectInput>, instance: &GUID) -> io::Result<Self> {
        let device = directinput.create_device(instance)?;
        let window = lock(&directinput.window).get()?;
        // Rumble needs exclusive access.
        // SAFETY: The window is valid.
        let result = unsafe {
            (device.methods().set_cooperative_level)(
                device.this(),
                window,
                DISCL_EXCLUSIVE | DISCL_BACKGROUND,
            )
        };
        check("SetCooperativeLevel", result)?;
        check("SetDataFormat", device.set_data_format())?;

        let mut capabilities = DIDEVCAPS {
            dwSize: size_of::<DIDEVCAPS>() as u32,
            ..Default::default()
        };
        if directinput.can_ask_for_force {
            // SAFETY: The pointer is valid.
            let result =
                unsafe { (device.methods().get_capabilities)(device.this(), &mut capabilities) };
            check("GetCapabilities", result)?;
        }
        let has_force = capabilities.dwFlags & DIDC_FORCEFEEDBACK != 0;
        if has_force {
            check("Acquire", device.acquire())?;
            // Not all controllers know these two.
            device.send_command(DISFFC_RESET);
            // SAFETY: The object is valid.
            check("Unacquire", unsafe {
                (device.methods().unacquire)(device.this())
            })?;
            device.set_number(PROPERTY_AUTO_CENTER, None, AUTO_CENTER_ON);
        }

        let parts = find_parts(&device);
        let result = device.set_number(PROPERTY_BUFFER_SIZE, None, QUEUE_LENGTH as u32);
        check("SetProperty", result)?;
        device.poll();
        // As in SDL, the controller gets a moment to tell its state.
        thread::sleep(Duration::from_millis(50));
        Ok(Self {
            effect: Mutex::default(),
            device,
            parts,
            is_buffered: result != DI_POLLEDDEVICE,
            has_force,
            queue: Mutex::default(),
            _directinput: directinput,
        })
    }

    /// `UpdateDINPUTJoystickState_Polled`.
    fn read_state(&self, queue: &mut Queue) {
        let mut state = State {
            axes: [0; 8],
            hats: [0; MAX_HATS],
            buttons: [0; MAX_BUTTONS],
        };
        let data: *mut State = &mut state;
        // SAFETY: The data format is that of `State`.
        let result = self.device.retry(|| unsafe {
            (self.device.methods().get_device_state)(
                self.device.this(),
                size_of::<State>() as u32,
                data.cast(),
            )
        });
        if result != DI_OK {
            return;
        }
        for part in &self.parts {
            let value = match part.kind {
                PART_AXIS => state.axes[part.offset / 4] as u32,
                PART_HAT => state.hats[(part.offset - HATS_OFFSET) / 4],
                _ => state.buttons[part.offset - BUTTONS_OFFSET].into(),
            };
            queue.changes.push_back(report(part, value));
        }
    }

    /// `UpdateDINPUTJoystickState_Buffered`.
    fn read_changes(&self, queue: &mut Queue) {
        let mut data = [DIDEVICEOBJECTDATA::default(); QUEUE_LENGTH];
        let pointer = data.as_mut_ptr();
        let mut count = 0;
        let count_pointer: *mut u32 = &mut count;
        // SAFETY: There is room for as many as `count` says.
        let result = self.device.retry(|| unsafe {
            *count_pointer = QUEUE_LENGTH as u32;
            (self.device.methods().get_device_data)(
                self.device.this(),
                size_of::<DIDEVICEOBJECTDATA>() as u32,
                pointer,
                count_pointer,
                0,
            )
        });
        if result < 0 {
            return;
        }
        for change in data.iter().take(count as usize) {
            let parts = self.parts.iter();
            for part in parts.filter(|part| part.offset == change.dwOfs as usize) {
                queue.changes.push_back(report(part, change.dwData));
            }
        }
        // Some changes are lost, but the state isn't.
        if result == DI_BUFFEROVERFLOW {
            self.read_state(queue);
        }
    }

    /// `SDL_DINPUT_JoystickInitRumble`.
    fn create_effect(&self, magnitude: u32) -> io::Result<Com<EffectVtbl>> {
        let device = &self.device;
        check("DISFFC_RESET", device.send_command(DISFFC_RESET))?;
        let result = device.send_command(DISFFC_SETACTUATORSON);
        check("DISFFC_SETACTUATORSON", result)?;
        let mut effect = null_mut();
        let result = with_effect(magnitude, |data| {
            // SAFETY: DirectInput copies the data, whose pointers are valid.
            unsafe {
                (device.methods().create_effect)(
                    device.this(),
                    &GUID_Sine,
                    data,
                    &mut effect,
                    null_mut(),
                )
            }
        });
        check("CreateEffect", result)?;
        // SAFETY: This interface is what the method makes.
        unsafe { Com::new(effect) }.ok_or_else(|| io::ErrorKind::NotFound.into())
    }
}

/// `CreateRumbleEffectData`, for as long as the call takes.
fn with_effect(magnitude: u32, call: impl FnOnce(*const DIEFFECT) -> HRESULT) -> HRESULT {
    let mut periodic = DIPERIODIC {
        dwMagnitude: magnitude,
        dwPeriod: 1_000_000,
        ..Default::default()
    };
    // The places of X and Y in `State`.
    let mut axes = [0, 4];
    let mut direction = [0, 0];
    let effect = DIEFFECT {
        dwSize: size_of::<DIEFFECT>() as u32,
        dwFlags: DIEFF_OBJECTOFFSETS | DIEFF_CARTESIAN,
        // The longest rumble of `Gamepad`, in microseconds.
        dwDuration: 0xffff * 1000,
        dwSamplePeriod: 0,
        dwGain: DI_FFNOMINALMAX,
        dwTriggerButton: DIEB_NOTRIGGER,
        dwTriggerRepeatInterval: 0,
        cAxes: axes.len() as u32,
        rgdwAxes: axes.as_mut_ptr(),
        rglDirection: direction.as_mut_ptr(),
        lpEnvelope: null_mut(),
        cbTypeSpecificParams: size_of::<DIPERIODIC>() as u32,
        lpvTypeSpecificParams: (&raw mut periodic).cast(),
        dwStartDelay: 0,
    };
    call(&effect)
}

/// DirectInput has one strength, which goes to 10000.
fn magnitude(low: u16, high: u16) -> u32 {
    (u32::from(low / 2) + u32::from(high / 2)) / 2 * DI_FFNOMINALMAX / 0x7fff
}

fn report(part: &Part, value: u32) -> [u8; REPORT_LENGTH] {
    let [low, high] = (value as u16).to_le_bytes();
    [part.kind, part.index, low, high]
}

impl HidDevice for DirectInputDevice {
    /// `SDL_DINPUT_JoystickUpdate`. This never waits. A controller that is gone
    /// just stays as it was, until the next look for devices.
    fn read(&self, data: &mut [u8], _: Duration) -> io::Result<usize> {
        let mut queue = lock(&self.queue);
        if queue.changes.is_empty() && !queue.is_told {
            self.device.poll();
            if self.is_buffered && queue.had_first {
                self.read_changes(&mut queue);
            } else {
                self.read_state(&mut queue);
                queue.had_first = true;
            }
            queue.is_told = true;
        }
        let Some(report) = queue.changes.pop_front() else {
            queue.is_told = false;
            return Ok(0);
        };
        let Some(data) = data.get_mut(..REPORT_LENGTH) else {
            return Err(io::ErrorKind::InvalidInput.into());
        };
        data.copy_from_slice(&report);
        Ok(REPORT_LENGTH)
    }

    /// `SDL_DINPUT_JoystickRumble`.
    fn write(&self, data: &[u8]) -> io::Result<()> {
        let &[0, a, b, c, d] = data else {
            return Err(io::ErrorKind::InvalidInput.into());
        };
        let magnitude = magnitude(u16::from_le_bytes([a, b]), u16::from_le_bytes([c, d]));
        let mut effect = lock(&self.effect);
        let effect = match &mut *effect {
            Some(effect) => {
                let result = self.device.retry(|| {
                    with_effect(magnitude, |data| {
                        let flags = DIEP_DURATION | DIEP_TYPESPECIFICPARAMS;
                        // SAFETY: DirectInput copies the data, whose pointers
                        // are valid.
                        unsafe { (effect.methods().set_parameters)(effect.this(), data, flags) }
                    })
                });
                check("SetParameters", result)?;
                effect
            }
            none => none.insert(self.create_effect(magnitude)?),
        };
        // SAFETY: The object is valid.
        let result = self
            .device
            .retry(|| unsafe { (effect.methods().start)(effect.this(), 1, 0) });
        check("Start", result).map(|_| ())
    }

    fn feature_report(&self, data: &mut [u8]) -> io::Result<usize> {
        let count = |kind| self.parts.iter().filter(|part| part.kind == kind).count() as u8;
        let parts = [
            FEATURE_PARTS,
            count(PART_AXIS),
            count(PART_BUTTON),
            count(PART_HAT),
            self.has_force.into(),
        ];
        match data.get_mut(..FEATURE_LENGTH) {
            Some(data) if data[0] == FEATURE_PARTS => data.copy_from_slice(&parts),
            _ => return Err(io::ErrorKind::InvalidInput.into()),
        }
        Ok(FEATURE_LENGTH)
    }
}

impl Drop for DirectInputDevice {
    fn drop(&mut self) {
        // SAFETY: The objects are valid.
        unsafe {
            if let Some(effect) = &*lock(&self.effect) {
                (effect.methods().unload)(effect.this());
            }
            (self.device.methods().unacquire)(self.device.this());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn works_without_a_controller() {
        let Some(directinput) = DirectInput::load() else {
            return;
        };
        for info in directinput.enumerate(&[], true) {
            assert!(directinput.instance_of_path(&info.path).is_some());
        }
        assert!(directinput.instance_of_path("x").is_none());
        assert!(directinput.create_device(&GUID::from_u128(1)).is_err());
        let mut window = lock(&directinput.window);
        let first = window.get().unwrap();
        assert_eq!(window.get().unwrap(), first);
    }

    /// The system's keyboard is always there, so it can show that the
    /// interfaces are described correctly.
    #[test]
    fn methods_are_in_the_right_places() {
        const SYSTEM_KEYBOARD: GUID = GUID::from_u128(0x6f1d2b61_d5a0_11cf_bfc7_444553540000);
        let Some(directinput) = DirectInput::load().map(Arc::new) else {
            return;
        };
        let Ok(keyboard) = directinput.create_device(&SYSTEM_KEYBOARD) else {
            return;
        };
        let mut capabilities = DIDEVCAPS {
            dwSize: size_of::<DIDEVCAPS>() as u32,
            ..Default::default()
        };
        // SAFETY: The pointer is valid.
        let result =
            unsafe { (keyboard.methods().get_capabilities)(keyboard.this(), &mut capabilities) };
        assert_eq!(result, DI_OK);
        assert_ne!(capabilities.dwButtons, 0);
        let parts = find_parts(&keyboard);
        assert!(parts.iter().all(|part| part.kind == PART_BUTTON));
        assert!(!parts.is_empty());
        let result = keyboard.set_number(PROPERTY_BUFFER_SIZE, None, 8);
        assert!(result >= 0, "{result:#x}");
        // Only controllers have a name, path and ids to read.
        assert_eq!(keyboard.number(PROPERTY_BUFFER_SIZE).unwrap(), 8);
        assert!(keyboard.set_data_format() >= 0);
        // Without force feedback this has to fail, but not to crash.
        assert!(keyboard.send_command(DISFFC_RESET) < 0);
    }

    #[test]
    fn parts_are_numbered_by_their_place() {
        let part = |kind, index, offset| Part {
            kind,
            index,
            offset,
        };
        let found = vec![
            part(PART_BUTTON, 0, 48),
            part(PART_AXIS, 0, 20),
            part(PART_AXIS, 0, 0),
            part(PART_HAT, 0, 32),
            part(PART_BUTTON, 0, 49),
        ];
        let expected = [
            part(PART_AXIS, 0, 0),
            part(PART_AXIS, 1, 20),
            part(PART_HAT, 0, 32),
            part(PART_BUTTON, 0, 48),
            part(PART_BUTTON, 1, 49),
        ];
        assert_eq!(number_parts(found), expected);
        assert_eq!((HATS_OFFSET, BUTTONS_OFFSET), (32, 48));
        assert_eq!(size_of::<State>(), 176);
    }

    #[test]
    fn strengths_become_one() {
        assert_eq!(magnitude(0, 0), 0);
        assert_eq!(magnitude(0xffff, 0xffff), 10000);
        assert_eq!(magnitude(0xffff, 0), 4999);
    }
}
