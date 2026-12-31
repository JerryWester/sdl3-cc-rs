//! HID devices on Windows.
//!
//! Translated from HIDAPI's `windows/hid.c`, Copyright 2022 the libusb/hidapi
//! team, Alan Ott and Signal 11 Software, used under the BSD-style license in
//! `licenses/HIDAPI-BSD.txt`. This is an altered version. What differs most:
//!
//! - Devices that are no controllers are skipped before their names are read.
//! - Hotplug uses `CM_Register_Notification` instead of SDL's hidden window,
//!   so it doesn't need a message loop.
//! - A write that times out is cancelled, so Windows never keeps a pointer to
//!   a buffer that is gone.

use std::ffi::c_void;
use std::io;
use std::ptr::{null, null_mut};
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use windows_sys::Win32::Devices::DeviceAndDriverInstallation::*;
use windows_sys::Win32::Devices::HumanInterfaceDevice::*;
use windows_sys::Win32::Devices::Properties::*;
use windows_sys::Win32::Foundation::*;
use windows_sys::Win32::Storage::FileSystem::*;
use windows_sys::Win32::System::IO::*;
use windows_sys::Win32::System::Threading::*;
use windows_sys::core::GUID;

use super::directinput::{DirectInput, DirectInputDevice};
use super::xinput::{self, XInput, XInputDevice};
use super::{Bus, HidBackend, HidDevice, HidInfo, Source, is_controller_usage};

/// `IOCTL_HID_GET_FEATURE` of hidclass.h, which windows-sys lacks.
const IOCTL_HID_GET_FEATURE: u32 = 0x000b_0192;

const WRITE_TIMEOUT_MS: u32 = 1000;

/// The most characters asked for in a string. Some USB devices fail when they
/// are asked for more than 126.
const MAX_STRING: usize = 256;
const MAX_STRING_USB: usize = 126;

const BLUETOOTH_PROPERTIES: GUID = GUID::from_u128(0x2bd67d8b_8beb_48d5_87e0_6cda3428040a);
const BLUETOOTH_ADDRESS: DEVPROPKEY = DEVPROPKEY {
    fmtid: BLUETOOTH_PROPERTIES,
    pid: 1,
};
const BLUETOOTH_MANUFACTURER: DEVPROPKEY = DEVPROPKEY {
    fmtid: BLUETOOTH_PROPERTIES,
    pid: 4,
};
const BLUETOOTH_MODEL: DEVPROPKEY = DEVPROPKEY {
    fmtid: BLUETOOTH_PROPERTIES,
    pid: 5,
};

/// Devices that hang or misbehave when they are asked for details. A product
/// of 0 stands for all of the vendor's.
const KNOWN_BAD: &[(u16, u16)] = &[
    (0x045e, 0x0822), // Microsoft Precision Mouse
    (0x0738, 0x2217), // SPEEDLINK COMPETITION PRO, turns into an Android controller
    (0x0d8c, 0x0014), // Sharkoon Skiller SGH2 headset
    (0x1532, 0x0109), // Razer Lycosa keyboard
    (0x1532, 0x010b), // Razer Arctosa keyboard
    (0x1532, 0x0227), // Razer Huntsman keyboard
    (0x1b1c, 0x1b3d), // Corsair keyboard
    (0x1ccf, 0x0000), // All Konami Amusement devices
];

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// A handle that is closed on drop.
struct Handle(HANDLE);

// SAFETY: File and event handles can be used from any thread.
unsafe impl Send for Handle {}
unsafe impl Sync for Handle {}

impl Drop for Handle {
    fn drop(&mut self) {
        // SAFETY: The handle is valid and owned by this value.
        unsafe { CloseHandle(self.0) };
    }
}

fn open_file(path: &[u16], access: u32) -> io::Result<Handle> {
    debug_assert_eq!(path.last(), Some(&0));
    // SAFETY: `path` ends with a zero, the other pointers may be null.
    let handle = unsafe {
        CreateFileW(
            path.as_ptr(),
            access,
            FILE_SHARE_READ | FILE_SHARE_WRITE,
            null(),
            OPEN_EXISTING,
            FILE_FLAG_OVERLAPPED,
            null_mut(),
        )
    };
    if handle == INVALID_HANDLE_VALUE {
        return Err(io::Error::last_os_error());
    }
    Ok(Handle(handle))
}

/// What Windows needs for as long as an operation runs.
///
/// The `OVERLAPPED` is on the heap because Windows writes to it, whatever
/// happens to this value meanwhile. It is only reached through a raw pointer.
struct Operation {
    overlapped: *mut OVERLAPPED,
    event: Handle,
}

// SAFETY: The pointer is owned, and overlapped operations are not tied to a
// thread except that Windows cancels them when theirs ends.
unsafe impl Send for Operation {}

impl Operation {
    fn new() -> io::Result<Self> {
        // SAFETY: All pointers may be null.
        let event = unsafe { CreateEventW(null(), TRUE, FALSE, null()) };
        if event.is_null() {
            return Err(io::Error::last_os_error());
        }
        let overlapped = OVERLAPPED {
            hEvent: event,
            ..Default::default()
        };
        Ok(Self {
            overlapped: Box::into_raw(Box::new(overlapped)),
            event: Handle(event),
        })
    }

    /// Prepares for the next operation. None may be running.
    fn reset(&mut self) {
        // SAFETY: The pointer comes from `Box::into_raw`, and no operation
        // uses it at the moment.
        unsafe {
            *self.overlapped = OVERLAPPED {
                hEvent: self.event.0,
                ..Default::default()
            };
            ResetEvent(self.event.0);
        }
    }

    /// Whether the operation ended within the time.
    fn wait(&self, milliseconds: u32) -> io::Result<bool> {
        // SAFETY: The event is valid.
        match unsafe { WaitForSingleObject(self.event.0, milliseconds) } {
            WAIT_OBJECT_0 => Ok(true),
            WAIT_TIMEOUT => Ok(false),
            _ => Err(io::Error::last_os_error()),
        }
    }

    /// The number of bytes that were transferred. Waits for the end.
    fn finish(&self, file: &Handle) -> io::Result<usize> {
        let mut transferred = 0;
        // SAFETY: Both handles are valid, and the operation was started on
        // `file` with this `OVERLAPPED`.
        let ok = unsafe { GetOverlappedResult(file.0, self.overlapped, &mut transferred, TRUE) };
        if ok == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(transferred as usize)
    }

    /// Stops the operation and waits until Windows is done with the buffers.
    fn cancel(&self, file: &Handle) {
        // SAFETY: As in `finish`.
        unsafe { CancelIoEx(file.0, self.overlapped) };
        let _ = self.finish(file);
    }
}

impl Drop for Operation {
    fn drop(&mut self) {
        // SAFETY: The pointer comes from `Box::into_raw`. `WindowsDevice`
        // ends all operations before it drops them.
        drop(unsafe { Box::from_raw(self.overlapped) });
    }
}

/// A buffer that Windows can write to while an operation runs.
struct Buffer {
    data: *mut [u8],
}

// SAFETY: The pointer is owned.
unsafe impl Send for Buffer {}

impl Buffer {
    fn new(len: usize) -> Self {
        Self {
            data: Box::into_raw(vec![0; len].into_boxed_slice()),
        }
    }

    fn len(&self) -> usize {
        self.data.len()
    }

    fn as_ptr(&self) -> *mut u8 {
        self.data.cast()
    }

    /// The content. No operation may be running.
    fn get(&mut self) -> &mut [u8] {
        // SAFETY: The pointer comes from `Box::into_raw`, and nothing else
        // uses the buffer while no operation runs.
        unsafe { &mut *self.data }
    }
}

impl Drop for Buffer {
    fn drop(&mut self) {
        // SAFETY: The pointer comes from `Box::into_raw`.
        drop(unsafe { Box::from_raw(self.data) });
    }
}

struct Reader {
    operation: Operation,
    buffer: Buffer,
    /// Whether a read is running. It goes on between calls.
    is_pending: bool,
}

struct Writer {
    operation: Operation,
    output_report_length: usize,
}

struct WindowsDevice {
    feature_report_length: usize,
    reader: Mutex<Reader>,
    writer: Mutex<Writer>,
    file: Handle,
}

impl WindowsDevice {
    fn open(path: &str) -> io::Result<Self> {
        let path = to_wide(path);
        // Windows keeps some devices to itself, but feature reports still work
        // without the right to read and write.
        let file =
            open_file(&path, GENERIC_READ | GENERIC_WRITE).or_else(|_| open_file(&path, 0))?;
        // SAFETY: The handle is valid.
        if !unsafe { HidD_SetNumInputBuffers(file.0, 64) } {
            return Err(io::Error::last_os_error());
        }
        let caps = capabilities(&file)?;
        Ok(Self {
            feature_report_length: caps.FeatureReportByteLength.into(),
            reader: Mutex::new(Reader {
                operation: Operation::new()?,
                buffer: Buffer::new(caps.InputReportByteLength.into()),
                is_pending: false,
            }),
            writer: Mutex::new(Writer {
                operation: Operation::new()?,
                output_report_length: caps.OutputReportByteLength.into(),
            }),
            file,
        })
    }
}

impl Drop for WindowsDevice {
    fn drop(&mut self) {
        let reader = self.reader.get_mut();
        let reader = reader.unwrap_or_else(PoisonError::into_inner);
        if reader.is_pending {
            reader.operation.cancel(&self.file);
        }
    }
}

impl HidDevice for WindowsDevice {
    fn read(&self, data: &mut [u8], timeout: Duration) -> io::Result<usize> {
        let reader = &mut *lock(&self.reader);
        if !reader.is_pending {
            reader.buffer.get().fill(0);
            reader.operation.reset();
            // SAFETY: The buffer and the `OVERLAPPED` are on the heap, and
            // stay there until the operation has ended: `is_pending` keeps
            // this function from touching them and `drop` cancels it first.
            let ok = unsafe {
                ReadFile(
                    self.file.0,
                    reader.buffer.as_ptr(),
                    reader.buffer.len() as u32,
                    null_mut(),
                    reader.operation.overlapped,
                )
            };
            if ok == 0 {
                let err = io::Error::last_os_error();
                if err.raw_os_error() != Some(ERROR_IO_PENDING as i32) {
                    return Err(err);
                }
            }
            reader.is_pending = true;
        }

        let milliseconds = timeout.as_millis().min(u128::from(INFINITE - 1)) as u32;
        if !reader.operation.wait(milliseconds)? {
            return Ok(0);
        }
        let result = reader.operation.finish(&self.file);
        reader.is_pending = false;
        let read = match result {
            Ok(read) => read,
            // The thread that started the read has ended. The next call starts
            // another.
            Err(err) if err.raw_os_error() == Some(ERROR_OPERATION_ABORTED as i32) => {
                return Ok(0);
            }
            Err(err) => return Err(err),
        };
        let mut report = &reader.buffer.get()[..read];
        // Windows puts a 0 in front of reports without an id.
        if let [0, rest @ ..] = report {
            report = rest;
        }
        let len = report.len().min(data.len());
        data[..len].copy_from_slice(&report[..len]);
        Ok(len)
    }

    fn write(&self, data: &[u8]) -> io::Result<()> {
        let writer = &mut *lock(&self.writer);
        // Windows wants as many bytes as the longest report has.
        let mut buffer = Buffer::new(data.len().max(writer.output_report_length));
        buffer.get()[..data.len()].copy_from_slice(data);
        writer.operation.reset();
        // SAFETY: Both the buffer and the `OVERLAPPED` outlive the operation,
        // which has ended or is cancelled before this function returns.
        let ok = unsafe {
            WriteFile(
                self.file.0,
                buffer.as_ptr(),
                buffer.len() as u32,
                null_mut(),
                writer.operation.overlapped,
            )
        };
        if ok == 0 {
            let err = io::Error::last_os_error();
            if err.raw_os_error() != Some(ERROR_IO_PENDING as i32) {
                return Err(err);
            }
        }
        match writer.operation.wait(WRITE_TIMEOUT_MS) {
            Ok(true) => writer.operation.finish(&self.file).map(drop),
            Ok(false) => {
                writer.operation.cancel(&self.file);
                Err(io::ErrorKind::TimedOut.into())
            }
            Err(err) => {
                writer.operation.cancel(&self.file);
                Err(err)
            }
        }
    }

    fn feature_report(&self, data: &mut [u8]) -> io::Result<usize> {
        // `HidD_GetFeature` would not tell the length.
        let mut operation = Operation::new()?;
        operation.reset();
        let len = data.len() as u32;
        let pointer: *mut c_void = data.as_mut_ptr().cast();
        // SAFETY: `data` and the `OVERLAPPED` outlive the operation, because
        // `finish` waits for its end.
        let ok = unsafe {
            DeviceIoControl(
                self.file.0,
                IOCTL_HID_GET_FEATURE,
                pointer,
                len,
                pointer,
                len,
                null_mut(),
                operation.overlapped,
            )
        };
        if ok == 0 {
            let err = io::Error::last_os_error();
            if err.raw_os_error() != Some(ERROR_IO_PENDING as i32) {
                return Err(err);
            }
        }
        let read = operation.finish(&self.file)?;
        // Without report ids the leading 0 isn't counted.
        let read = if data.first() == Some(&0) {
            read + 1
        } else {
            read
        };
        Ok(read.min(data.len()))
    }

    fn send_feature_report(&self, data: &[u8]) -> io::Result<()> {
        // Windows wants as many bytes as the longest report has.
        let mut data = data.to_vec();
        data.resize(data.len().max(self.feature_report_length), 0);
        // SAFETY: The handle and the pointer are valid.
        if !unsafe { HidD_SetFeature(self.file.0, data.as_ptr().cast(), data.len() as u32) } {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }
}

/// When to look for devices.
struct Changes {
    /// How many HID devices have come or gone, plus one.
    count: AtomicU32,
    /// The time of the last one, in milliseconds since `start`.
    last: AtomicU64,
    start: Instant,
}

impl Changes {
    fn new() -> Self {
        Self {
            count: AtomicU32::new(1),
            last: AtomicU64::new(0),
            start: Instant::now(),
        }
    }

    fn add(&self) {
        let now = self.start.elapsed().as_millis() as u64;
        self.last.store(now, Ordering::Relaxed);
        self.count.fetch_add(1, Ordering::Release);
    }

    /// A number that changes at once, and again when all parts of Windows know
    /// the device. XInput can be late. The times are SDL's.
    fn stage(&self) -> u32 {
        let count = self.count.load(Ordering::Acquire);
        let now = self.start.elapsed().as_millis() as u64;
        let age = now.saturating_sub(self.last.load(Ordering::Relaxed));
        let stage = match age {
            _ if count == 1 => 0,
            0..300 => 0,
            300..2000 => 1,
            _ => 2,
        };
        count.wrapping_mul(3).wrapping_add(stage)
    }
}

/// Tells about HID devices that come and go.
struct Notification {
    handle: HCMNOTIFICATION,
    /// From `Arc::into_raw`, for the callback.
    changes: *const Changes,
}

// SAFETY: The handle can be used from any thread, and so can what the pointer
// points to.
unsafe impl Send for Notification {}

unsafe extern "system" fn on_device_change(
    _: HCMNOTIFICATION,
    context: *const c_void,
    action: CM_NOTIFY_ACTION,
    _: *const CM_NOTIFY_EVENT_DATA,
    _: u32,
) -> u32 {
    if action == CM_NOTIFY_ACTION_DEVICEINTERFACEARRIVAL
        || action == CM_NOTIFY_ACTION_DEVICEINTERFACEREMOVAL
    {
        // SAFETY: `Notification` keeps the target until it has unregistered
        // this callback.
        let changes = unsafe { &*context.cast::<Changes>() };
        changes.add();
    }
    ERROR_SUCCESS
}

impl Notification {
    fn new(changes: Arc<Changes>) -> io::Result<Self> {
        let filter = CM_NOTIFY_FILTER {
            cbSize: size_of::<CM_NOTIFY_FILTER>() as u32,
            Flags: 0,
            FilterType: CM_NOTIFY_FILTER_TYPE_DEVICEINTERFACE,
            Reserved: 0,
            u: CM_NOTIFY_FILTER_0 {
                DeviceInterface: CM_NOTIFY_FILTER_0_0 {
                    ClassGuid: hid_class(),
                },
            },
        };
        let mut this = Self {
            handle: Default::default(),
            changes: Arc::into_raw(changes),
        };
        // SAFETY: The filter is only read during the call. The context lives
        // until `drop` has unregistered the callback.
        let result = unsafe {
            CM_Register_Notification(
                &filter,
                this.changes.cast(),
                Some(on_device_change),
                &mut this.handle,
            )
        };
        if result != CR_SUCCESS {
            this.handle = Default::default();
            return Err(config_error("CM_Register_Notification", result));
        }
        Ok(this)
    }
}

impl Drop for Notification {
    fn drop(&mut self) {
        if self.handle != HCMNOTIFICATION::default() {
            // SAFETY: The handle is valid. This waits for running callbacks.
            unsafe { CM_Unregister_Notification(self.handle) };
        }
        // SAFETY: The pointer comes from `Arc::into_raw`, and no callback uses
        // it anymore.
        drop(unsafe { Arc::from_raw(self.changes) });
    }
}

pub(super) struct WindowsHid {
    changes: Arc<Changes>,
    xinput: Option<Arc<XInput>>,
    directinput: Option<Arc<DirectInput>>,
    _notification: Notification,
}

impl WindowsHid {
    pub fn new() -> io::Result<Self> {
        let changes = Arc::new(Changes::new());
        Ok(Self {
            _notification: Notification::new(changes.clone())?,
            changes,
            xinput: XInput::load().map(Arc::new),
            directinput: DirectInput::load().map(Arc::new),
        })
    }
}

impl HidBackend for WindowsHid {
    fn enumerate(&self) -> io::Result<Vec<HidInfo>> {
        let list = interface_list()?;
        let mut found: Vec<_> = strings(&list).filter_map(describe).collect();
        if let Some(directinput) = &self.directinput {
            let others = directinput.enumerate(&found, self.xinput.is_some());
            found.extend(others);
        }
        if let Some(xinput) = &self.xinput {
            found.extend(xinput.enumerate());
        }
        Ok(found)
    }

    fn open(&self, path: &str) -> io::Result<Arc<dyn HidDevice>> {
        if let Some(xinput) = &self.xinput
            && let Some(user) = xinput::user_of_path(path)
        {
            return Ok(Arc::new(XInputDevice::new(xinput.clone(), user)));
        }
        if let Some(directinput) = &self.directinput
            && let Some(instance) = directinput.instance_of_path(path)
        {
            let device = DirectInputDevice::open(directinput.clone(), &instance)?;
            return Ok(Arc::new(device));
        }
        Ok(Arc::new(WindowsDevice::open(path)?))
    }

    fn change_count(&self) -> u32 {
        self.changes.stage()
    }
}

fn config_error(function: &str, result: CONFIGRET) -> io::Error {
    io::Error::other(format!("{function} failed with CONFIGRET {result:#x}"))
}

fn hid_class() -> GUID {
    let mut guid = GUID::from_u128(0);
    // SAFETY: The pointer is valid.
    unsafe { HidD_GetHidGuid(&mut guid) };
    guid
}

/// The paths of all HID devices, each with a zero behind it.
fn interface_list() -> io::Result<Vec<u16>> {
    let class = hid_class();
    loop {
        let mut len = 0;
        // SAFETY: All pointers are valid or may be null.
        let result = unsafe {
            CM_Get_Device_Interface_List_SizeW(
                &mut len,
                &class,
                null(),
                CM_GET_DEVICE_INTERFACE_LIST_PRESENT,
            )
        };
        if result != CR_SUCCESS {
            return Err(config_error("CM_Get_Device_Interface_List_SizeW", result));
        }
        let mut list = vec![0; len as usize];
        // SAFETY: `list` has room for `len` characters.
        let result = unsafe {
            CM_Get_Device_Interface_ListW(
                &class,
                null(),
                list.as_mut_ptr(),
                len,
                CM_GET_DEVICE_INTERFACE_LIST_PRESENT,
            )
        };
        match result {
            CR_SUCCESS => return Ok(list),
            // The list has grown since.
            CR_BUFFER_SMALL => {}
            _ => return Err(config_error("CM_Get_Device_Interface_ListW", result)),
        }
    }
}

/// The strings of a list that ends with an empty one.
fn strings(list: &[u16]) -> impl Iterator<Item = String> + '_ {
    list.split(|&c| c == 0)
        .take_while(|s| !s.is_empty())
        .map(String::from_utf16_lossy)
}

fn to_wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain([0]).collect()
}

/// The text before the first zero.
pub(super) fn from_wide(s: &[u16]) -> String {
    let len = s.iter().position(|&c| c == 0).unwrap_or(s.len());
    String::from_utf16_lossy(&s[..len])
}

/// Reads the details of a device, or `None` if it is no controller.
fn describe(path: String) -> Option<HidInfo> {
    // XInput pads don't give real HID reports here. `XInput` has them.
    if path.to_ascii_uppercase().contains("&IG_") {
        log::debug!("skipped an XInput pad, {path}");
        return None;
    }
    let wide_path = to_wide(&path);
    let file = open_file(&wide_path, 0).ok()?;
    let mut attributes = HIDD_ATTRIBUTES {
        Size: size_of::<HIDD_ATTRIBUTES>() as u32,
        ..Default::default()
    };
    // SAFETY: The handle and the pointer are valid.
    if !unsafe { HidD_GetAttributes(file.0, &mut attributes) } {
        return None;
    }
    let (vendor_id, product_id) = (attributes.VendorID, attributes.ProductID);
    if KNOWN_BAD
        .iter()
        .any(|&(v, p)| v == vendor_id && (p == product_id || p == 0))
    {
        return None;
    }
    let (usage_page, usage) =
        capabilities(&file).map_or((0, 0), |caps| (caps.UsagePage, caps.Usage));
    if !is_controller_usage((vendor_id, product_id), usage_page, usage) {
        log::trace!("skipped {path}, it has the usage {usage_page:#x}/{usage:#x}");
        return None;
    }

    let parent = parent_of(&wide_path);
    let (bus, is_low_energy) = parent.map_or((Bus::Unknown, false), bus_of);
    let interface = interface_of(&path);
    let mut info = HidInfo {
        path,
        vendor_id,
        product_id,
        version: attributes.VersionNumber,
        serial: hid_string(&file, bus, HidD_GetSerialNumberString),
        manufacturer: hid_string(&file, bus, HidD_GetManufacturerString),
        product: hid_string(&file, bus, HidD_GetProductString),
        bus,
        interface,
        source: Source::Hid,
    };
    match parent {
        Some(node) if bus == Bus::Usb => complete_usb(&mut info, node),
        Some(node) if is_low_energy => complete_low_energy(&mut info, node),
        _ => {}
    }
    Some(info)
}

/// The number behind `MI_` in a path such as `\\\\?\\HID#VID_28DE&PID_1304&MI_02#…`.
fn interface_of(path: &str) -> Option<u8> {
    let path = path.to_ascii_uppercase();
    let (_, rest) = path.split_once("&MI_")?;
    u8::from_str_radix(rest.get(..2)?, 16).ok()
}

fn capabilities(file: &Handle) -> io::Result<HIDP_CAPS> {
    let mut data = Default::default();
    // SAFETY: The handle and the pointer are valid.
    if !unsafe { HidD_GetPreparsedData(file.0, &mut data) } {
        return Err(io::Error::last_os_error());
    }
    let mut caps = HIDP_CAPS::default();
    // SAFETY: `data` is valid until it is freed, which happens once.
    let status = unsafe {
        let status = HidP_GetCaps(data, &mut caps);
        HidD_FreePreparsedData(data);
        status
    };
    if status != HIDP_STATUS_SUCCESS {
        return Err(io::Error::other(format!("HidP_GetCaps: {status:#x}")));
    }
    Ok(caps)
}

type StringFn = unsafe extern "system" fn(HANDLE, *mut c_void, u32) -> bool;

/// One of the texts a device has about itself. Empty if it has none.
fn hid_string(file: &Handle, bus: Bus, function: StringFn) -> String {
    let len = match bus {
        Bus::Usb => MAX_STRING_USB,
        _ => MAX_STRING,
    };
    let mut text = [0u16; MAX_STRING + 1];
    let bytes = (len * size_of::<u16>()) as u32;
    // SAFETY: `text` has room for more than `bytes`.
    if !unsafe { function(file.0, text.as_mut_ptr().cast(), bytes) } {
        return String::new();
    }
    from_wide(&text)
}

/// Reads a property with the function `get`, which takes the type, the buffer
/// and the buffer's length.
fn property(
    kind: DEVPROPTYPE,
    get: impl Fn(&mut DEVPROPTYPE, *mut u8, &mut u32) -> CONFIGRET,
) -> Option<Vec<u16>> {
    let (mut found, mut len) = (0, 0);
    if get(&mut found, null_mut(), &mut len) != CR_BUFFER_SMALL || found != kind {
        return None;
    }
    let mut value = vec![0u16; (len as usize).div_ceil(size_of::<u16>())];
    if get(&mut found, value.as_mut_ptr().cast(), &mut len) != CR_SUCCESS {
        return None;
    }
    Some(value)
}

fn node_property(node: u32, key: &DEVPROPKEY, kind: DEVPROPTYPE) -> Option<Vec<u16>> {
    property(kind, |found, value, len| {
        // SAFETY: `value` is null or has room for `len` bytes.
        unsafe { CM_Get_DevNode_PropertyW(node, key, found, value, len, 0) }
    })
}

fn node_string(node: u32, key: &DEVPROPKEY) -> Option<String> {
    node_property(node, key, DEVPROP_TYPE_STRING).map(|value| from_wide(&value))
}

fn parent(node: u32) -> Option<u32> {
    let mut parent = 0;
    // SAFETY: The pointer is valid.
    let result = unsafe { CM_Get_Parent(&mut parent, node, 0) };
    (result == CR_SUCCESS).then_some(parent)
}

/// The device that the HID device at this path belongs to.
fn parent_of(path: &[u16]) -> Option<u32> {
    let id = property(DEVPROP_TYPE_STRING, |found, value, len| {
        // SAFETY: `path` ends with a zero. `value` is null or has room for
        // `len` bytes.
        unsafe {
            CM_Get_Device_Interface_PropertyW(
                path.as_ptr(),
                &DEVPKEY_Device_InstanceId,
                found,
                value,
                len,
                0,
            )
        }
    })?;
    let mut node = 0;
    // SAFETY: Windows ends strings of this type with a zero.
    let result = unsafe { CM_Locate_DevNodeW(&mut node, id.as_ptr(), CM_LOCATE_DEVNODE_NORMAL) };
    if result != CR_SUCCESS {
        return None;
    }
    parent(node)
}

/// How the device is connected, and whether that is Bluetooth Low Energy.
fn bus_of(node: u32) -> (Bus, bool) {
    let ids = node_property(
        node,
        &DEVPKEY_Device_CompatibleIds,
        DEVPROP_TYPE_STRING_LIST,
    );
    ids.map_or((Bus::Unknown, false), |ids| bus_from_ids(strings(&ids)))
}

fn bus_from_ids(ids: impl Iterator<Item = String>) -> (Bus, bool) {
    for id in ids {
        let id = id.to_ascii_uppercase();
        if id.contains("USB") {
            return (Bus::Usb, false);
        } else if id.contains("BTHENUM") {
            return (Bus::Bluetooth, false);
        } else if id.contains("BTHLEDEVICE") {
            return (Bus::Bluetooth, true);
        }
    }
    (Bus::Unknown, false)
}

/// The hexadecimal number behind `token`.
fn number_after(text: &str, token: &str) -> Option<u32> {
    let text = &text[text.find(token)? + token.len()..];
    let end = text.find(|c: char| !c.is_ascii_hexdigit());
    u32::from_str_radix(&text[..end.unwrap_or(text.len())], 16).ok()
}

/// The serial number in the instance id of a USB device, if it has one. An id
/// with a `&` is only made up by Windows.
fn serial_from_instance(id: &str) -> Option<&str> {
    let (_, serial) = id.rsplit_once('\\')?;
    (!serial.contains('&')).then_some(serial)
}

/// Fills what a USB device didn't tell about itself.
fn complete_usb(info: &mut HidInfo, mut node: u32) {
    let Some(id) = node_string(node, &DEVPKEY_Device_InstanceId) else {
        return;
    };
    if number_after(&id.to_ascii_uppercase(), "IG_").is_some() {
        let Some(up) = parent(node) else { return };
        node = up;
    }
    let ids = node_property(node, &DEVPKEY_Device_HardwareIds, DEVPROP_TYPE_STRING_LIST);
    let Some(ids) = ids else { return };
    let mut is_composite = false;
    for id in strings(&ids) {
        let id = id.to_ascii_uppercase();
        if info.version == 0 {
            info.version = number_after(&id, "REV_").unwrap_or(0) as u16;
        }
        is_composite |= number_after(&id, "MI_").is_some();
    }
    if info.manufacturer.is_empty() {
        info.manufacturer = node_string(node, &DEVPKEY_Device_Manufacturer).unwrap_or_default();
    }
    if info.serial.is_empty() {
        let device = if is_composite {
            parent(node)
        } else {
            Some(node)
        };
        let id = device.and_then(|node| node_string(node, &DEVPKEY_Device_InstanceId));
        if let Some(serial) = id.as_deref().and_then(serial_from_instance) {
            info.serial = serial.to_owned();
        }
    }
}

/// Fills what a Bluetooth Low Energy device didn't tell about itself. The
/// functions of hid.dll have no texts for these.
fn complete_low_energy(info: &mut HidInfo, node: u32) {
    if info.manufacturer.is_empty() {
        info.manufacturer = node_string(node, &BLUETOOTH_MANUFACTURER).unwrap_or_default();
    }
    if info.serial.is_empty() {
        info.serial = node_string(node, &BLUETOOTH_ADDRESS).unwrap_or_default();
    }
    if info.product.is_empty() {
        info.product = node_string(node, &BLUETOOTH_MODEL)
            .or_else(|| node_string(parent(node)?, &DEVPKEY_NAME))
            .unwrap_or_default();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Goes through all the calls that need no controller.
    #[test]
    fn enumerates_the_system() {
        let hid = WindowsHid::new().unwrap();
        assert_ne!(hid.change_count(), 0);
        for info in hid.enumerate().unwrap() {
            assert!(!info.path.is_empty(), "{info:?}");
        }
        assert!(hid.open(r"\\?\hid#nothing").is_err());
    }

    /// Overlapped reads and writes, on a file in place of a controller.
    #[test]
    fn transfers_finish() {
        let path = std::env::temp_dir().join(format!("sdl3-cc-rs-{}", std::process::id()));
        std::fs::write(&path, [0, 1, 2, 3]).unwrap();
        let device = WindowsDevice {
            feature_report_length: 0,
            file: open_file(
                &to_wide(path.to_str().unwrap()),
                GENERIC_READ | GENERIC_WRITE,
            )
            .unwrap(),
            reader: Mutex::new(Reader {
                operation: Operation::new().unwrap(),
                buffer: Buffer::new(4),
                is_pending: false,
            }),
            writer: Mutex::new(Writer {
                operation: Operation::new().unwrap(),
                output_report_length: 4,
            }),
        };
        let mut data = [0; PACKET];
        let read = device.read(&mut data, Duration::from_secs(5)).unwrap();
        assert_eq!(data[..read], [1, 2, 3], "without the 0 of an absent id");
        device.write(&[5, 6]).unwrap();
        let read = device.read(&mut data, Duration::from_secs(5)).unwrap();
        assert_eq!(data[..read], [5, 6, 0, 0], "as long as the longest report");
        drop(device);
        std::fs::remove_file(path).unwrap();
    }
    const PACKET: usize = super::super::PACKET_LENGTH;

    #[test]
    fn ids_tell_the_bus() {
        let bus = |ids: &[&str]| bus_from_ids(ids.iter().map(|s| s.to_string()));
        assert_eq!(bus(&[r"USB\Class_03&SubClass_00"]), (Bus::Usb, false));
        assert_eq!(bus(&["bthenum\\x"]), (Bus::Bluetooth, false));
        assert_eq!(bus(&["x", "BTHLEDevice\\y"]), (Bus::Bluetooth, true));
        assert_eq!(bus(&[]), (Bus::Unknown, false));
    }

    #[test]
    fn ids_tell_numbers_and_serials() {
        let id = r"USB\VID_2DC8&PID_6012&REV_0114&MI_00";
        assert_eq!(number_after(id, "REV_"), Some(0x114));
        assert_eq!(number_after(id, "MI_"), Some(0));
        assert_eq!(number_after(id, "IG_"), None);
        assert_eq!(
            serial_from_instance(r"USB\VID_1&PID_2\ABC123"),
            Some("ABC123")
        );
        assert_eq!(serial_from_instance(r"USB\VID_1&PID_2\6&1a&0&2"), None);
    }

    #[test]
    fn interfaces_are_in_the_path() {
        let path = r"\\?\hid#vid_28de&pid_1304&mi_02#7&1a2b3c&0&0000#{4d1e55b2}";
        assert_eq!(interface_of(path), Some(2));
        assert_eq!(interface_of(r"\\?\hid#vid_28de&pid_1302#7&1a2b3c"), None);
        assert_eq!(interface_of("&mi_"), None);
    }
}
