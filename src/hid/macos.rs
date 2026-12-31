//! HID devices on macOS, from its IOKit.
//!
//! Translated from HIDAPI's `mac/hid.c`, Copyright 2022 the libusb/hidapi
//! team, Alan Ott and Signal 11 Software, used under the BSD-style license in
//! `licenses/HIDAPI-BSD.txt`. This is an altered version. What differs most:
//!
//! - Devices are found in the I/O Registry, without an `IOHIDManager`, which
//!   would need the program's run loop.
//! - Devices that are no controllers are skipped before their names are read.
//!
//! Controllers without a driver of their own are read part by part, as in
//! SDL's `SDL_iokitjoystick.c`. `elements` has more about that.

use std::collections::VecDeque;
use std::ffi::{CStr, c_char, c_int, c_void};
use std::io;
use std::ptr::{self, NonNull};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, Once, PoisonError, mpsc};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use super::elements::{self, Element};
use super::{Bus, HidBackend, HidDevice, HidInfo, Source, is_controller_usage};
use crate::drivers::generic::{
    FEATURE_LENGTH, FEATURE_PARTS, PART_AXIS, PART_BUTTON, PART_HAT, REPORT_LENGTH,
};
use crate::ids::{XBOX_360_WIRED, XBOX_ONE_BLUETOOTH};

/// What the paths start with, with the number in the registry after it.
const HID_PREFIX: &str = "DevSrvsID:";
const PARTS_PREFIX: &str = "IOKit:";

/// How many reports wait to be read before the oldest is dropped.
const MAX_WAITING: usize = 30;

type CFTypeRef = *const c_void;
type CFIndex = isize;
type CFTypeID = usize;
/// `io_object_t` and its subclasses, which are Mach ports.
type IoObject = u32;
/// `IOReturn` and `kern_return_t`.
type IoReturn = c_int;

const UTF8: u32 = 0x0800_0100;
const NUMBER_SINT32: CFIndex = 3;
const RUN_LOOP_FINISHED: i32 = 1;

const SUCCESS: IoReturn = 0;
const NOT_PRIVILEGED: IoReturn = 0xe000_02c1_u32 as IoReturn;
const EXCLUSIVE_ACCESS: IoReturn = 0xe000_02c5_u32 as IoReturn;
const NOT_PERMITTED: IoReturn = 0xe000_02e2_u32 as IoReturn;

const REPORT_OUTPUT: u32 = 1;
const REPORT_FEATURE: u32 = 2;

/// `kIOHIDElementTypeInput_Misc`, `_Button` and `_Axis`.
const ELEMENT_INPUTS: std::ops::RangeInclusive<u32> = 1..=3;
const ELEMENT_COLLECTION: u32 = 513;

type ReportCallback = extern "C" fn(*mut c_void, IoReturn, *mut c_void, u32, u32, *mut u8, CFIndex);
type RemovalCallback = extern "C" fn(*mut c_void, IoReturn, *mut c_void);
type MatchingCallback = extern "C" fn(*mut c_void, IoObject);

#[link(name = "CoreFoundation", kind = "framework")]
unsafe extern "C" {
    static kCFRunLoopDefaultMode: CFTypeRef;

    fn CFRetain(object: CFTypeRef) -> CFTypeRef;
    fn CFRelease(object: CFTypeRef);
    fn CFGetTypeID(object: CFTypeRef) -> CFTypeID;
    fn CFStringGetTypeID() -> CFTypeID;
    fn CFStringCreateWithCString(
        allocator: CFTypeRef,
        text: *const c_char,
        encoding: u32,
    ) -> CFTypeRef;
    fn CFStringGetLength(string: CFTypeRef) -> CFIndex;
    fn CFStringGetMaximumSizeForEncoding(length: CFIndex, encoding: u32) -> CFIndex;
    fn CFStringGetCString(
        string: CFTypeRef,
        buffer: *mut c_char,
        size: CFIndex,
        encoding: u32,
    ) -> u8;
    fn CFNumberGetTypeID() -> CFTypeID;
    fn CFNumberGetValue(number: CFTypeRef, kind: CFIndex, value: *mut c_void) -> u8;
    fn CFBooleanGetTypeID() -> CFTypeID;
    fn CFBooleanGetValue(boolean: CFTypeRef) -> u8;
    fn CFArrayGetTypeID() -> CFTypeID;
    fn CFArrayGetCount(array: CFTypeRef) -> CFIndex;
    fn CFArrayGetValueAtIndex(array: CFTypeRef, index: CFIndex) -> CFTypeRef;
    fn CFDictionaryGetTypeID() -> CFTypeID;
    fn CFDictionaryGetValue(dictionary: CFTypeRef, key: CFTypeRef) -> CFTypeRef;
    fn CFRunLoopGetCurrent() -> CFTypeRef;
    fn CFRunLoopRunInMode(mode: CFTypeRef, seconds: f64, return_after_one: u8) -> i32;
    fn CFRunLoopStop(run_loop: CFTypeRef);
}

#[link(name = "IOKit", kind = "framework")]
unsafe extern "C" {
    fn IOObjectRelease(object: IoObject) -> IoReturn;
    fn IOIteratorNext(iterator: IoObject) -> IoObject;
    fn IOServiceMatching(name: *const c_char) -> CFTypeRef;
    fn IORegistryEntryIDMatching(id: u64) -> CFTypeRef;
    fn IOServiceGetMatchingService(main_port: u32, matching: CFTypeRef) -> IoObject;
    fn IOServiceGetMatchingServices(
        main_port: u32,
        matching: CFTypeRef,
        iterator: *mut IoObject,
    ) -> IoReturn;
    fn IONotificationPortCreate(main_port: u32) -> *mut c_void;
    fn IONotificationPortSetDispatchQueue(port: *mut c_void, queue: *mut c_void);
    fn IOServiceAddMatchingNotification(
        port: *mut c_void,
        kind: *const c_char,
        matching: CFTypeRef,
        callback: MatchingCallback,
        context: *mut c_void,
        iterator: *mut IoObject,
    ) -> IoReturn;
    fn IORegistryEntryGetRegistryEntryID(entry: IoObject, id: *mut u64) -> IoReturn;
    fn IORegistryEntryGetParentEntry(
        entry: IoObject,
        plane: *const c_char,
        parent: *mut IoObject,
    ) -> IoReturn;
    fn IORegistryEntryCreateCFProperty(
        entry: IoObject,
        key: CFTypeRef,
        allocator: CFTypeRef,
        options: u32,
    ) -> CFTypeRef;

    fn IOHIDDeviceCreate(allocator: CFTypeRef, service: IoObject) -> CFTypeRef;
    fn IOHIDDeviceOpen(device: CFTypeRef, options: u32) -> IoReturn;
    fn IOHIDDeviceClose(device: CFTypeRef, options: u32) -> IoReturn;
    fn IOHIDDeviceScheduleWithRunLoop(device: CFTypeRef, run_loop: CFTypeRef, mode: CFTypeRef);
    fn IOHIDDeviceUnscheduleFromRunLoop(device: CFTypeRef, run_loop: CFTypeRef, mode: CFTypeRef);
    fn IOHIDDeviceRegisterInputReportCallback(
        device: CFTypeRef,
        report: *mut u8,
        length: CFIndex,
        callback: Option<ReportCallback>,
        context: *mut c_void,
    );
    fn IOHIDDeviceRegisterRemovalCallback(
        device: CFTypeRef,
        callback: Option<RemovalCallback>,
        context: *mut c_void,
    );
    fn IOHIDDeviceSetReport(
        device: CFTypeRef,
        kind: u32,
        id: CFIndex,
        report: *const u8,
        length: CFIndex,
    ) -> IoReturn;
    fn IOHIDDeviceGetReport(
        device: CFTypeRef,
        kind: u32,
        id: CFIndex,
        report: *mut u8,
        length: *mut CFIndex,
    ) -> IoReturn;
    fn IOHIDDeviceCopyMatchingElements(
        device: CFTypeRef,
        matching: CFTypeRef,
        options: u32,
    ) -> CFTypeRef;
    fn IOHIDDeviceGetValue(
        device: CFTypeRef,
        element: CFTypeRef,
        value: *mut CFTypeRef,
    ) -> IoReturn;
    fn IOHIDValueGetIntegerValue(value: CFTypeRef) -> CFIndex;
    fn IOHIDElementGetTypeID() -> CFTypeID;
    fn IOHIDElementGetType(element: CFTypeRef) -> u32;
    fn IOHIDElementGetCookie(element: CFTypeRef) -> u32;
    fn IOHIDElementGetUsagePage(element: CFTypeRef) -> u32;
    fn IOHIDElementGetUsage(element: CFTypeRef) -> u32;
    fn IOHIDElementGetLogicalMin(element: CFTypeRef) -> CFIndex;
    fn IOHIDElementGetLogicalMax(element: CFTypeRef) -> CFIndex;
    fn IOHIDElementGetChildren(element: CFTypeRef) -> CFTypeRef;
}

// libSystem, which every program has.
unsafe extern "C" {
    fn dispatch_queue_create(label: *const c_char, attributes: *mut c_void) -> *mut c_void;
}

fn check(result: IoReturn) -> io::Result<()> {
    match result {
        SUCCESS => Ok(()),
        NOT_PRIVILEGED | NOT_PERMITTED => Err(io::ErrorKind::PermissionDenied.into()),
        EXCLUSIVE_ACCESS => Err(io::Error::other(
            "another program has the device for itself",
        )),
        _ => Err(io::Error::other(format!("IOKit error {result:#010x}"))),
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// An object of CoreFoundation that this owns a reference to.
struct Object(NonNull<c_void>);

impl Object {
    /// # Safety
    ///
    /// `object` has to be null or a reference that nothing else releases.
    unsafe fn from_owned(object: CFTypeRef) -> Option<Self> {
        NonNull::new(object.cast_mut()).map(Self)
    }

    /// # Safety
    ///
    /// `object` has to be null or a valid object.
    unsafe fn from_borrowed(object: CFTypeRef) -> Option<Self> {
        let object = NonNull::new(object.cast_mut())?;
        // SAFETY: It is valid.
        unsafe { CFRetain(object.as_ptr()) };
        Some(Self(object))
    }

    fn string(text: &CStr) -> Option<Self> {
        // SAFETY: The text ends with a null, and the result is owned.
        unsafe { Self::from_owned(CFStringCreateWithCString(ptr::null(), text.as_ptr(), UTF8)) }
    }

    fn as_ptr(&self) -> CFTypeRef {
        self.0.as_ptr()
    }

    fn is(&self, kind: CFTypeID) -> bool {
        // SAFETY: The object is valid.
        unsafe { CFGetTypeID(self.as_ptr()) == kind }
    }

    fn to_i32(&self) -> Option<i32> {
        let mut value = 0i32;
        // SAFETY: It is a number, and the pointer is to a value of the kind
        // that is asked for. One that doesn't fit is cut off, as in SDL.
        unsafe {
            if !self.is(CFNumberGetTypeID()) {
                return None;
            }
            CFNumberGetValue(self.as_ptr(), NUMBER_SINT32, (&raw mut value).cast());
        }
        Some(value)
    }

    fn to_text(&self) -> Option<String> {
        // SAFETY: It is a string, and the length is that of the buffer.
        unsafe {
            if !self.is(CFStringGetTypeID()) {
                return None;
            }
            let length = CFStringGetLength(self.as_ptr());
            let size = CFStringGetMaximumSizeForEncoding(length, UTF8) + 1;
            let mut buffer = vec![0u8; usize::try_from(size).ok()?];
            if CFStringGetCString(self.as_ptr(), buffer.as_mut_ptr().cast(), size, UTF8) == 0 {
                return None;
            }
            let text = CStr::from_bytes_until_nul(&buffer).ok()?;
            Some(text.to_string_lossy().into_owned())
        }
    }

    fn is_true(&self) -> bool {
        // SAFETY: It is a boolean.
        unsafe { self.is(CFBooleanGetTypeID()) && CFBooleanGetValue(self.as_ptr()) != 0 }
    }

    /// What is in an array, or nothing if this is none.
    fn items(&self) -> Vec<Object> {
        // SAFETY: It is an array, and the numbers are in its range. Those that
        // are used here only have objects of CoreFoundation.
        unsafe {
            if !self.is(CFArrayGetTypeID()) {
                return Vec::new();
            }
            (0..CFArrayGetCount(self.as_ptr()))
                .filter_map(|index| {
                    Self::from_borrowed(CFArrayGetValueAtIndex(self.as_ptr(), index))
                })
                .collect()
        }
    }

    /// What a dictionary has for this key.
    fn get(&self, key: &CStr) -> Option<Object> {
        let key = Self::string(key)?;
        // SAFETY: It is a dictionary, whose values are objects.
        unsafe {
            if !self.is(CFDictionaryGetTypeID()) {
                return None;
            }
            Self::from_borrowed(CFDictionaryGetValue(self.as_ptr(), key.as_ptr()))
        }
    }
}

impl Drop for Object {
    fn drop(&mut self) {
        // SAFETY: The reference is this one's own.
        unsafe { CFRelease(self.as_ptr()) };
    }
}

/// Something in the I/O Registry.
struct Entry(IoObject);

impl Entry {
    fn new(object: IoObject) -> Option<Self> {
        (object != 0).then_some(Self(object))
    }

    fn property(&self, key: &CStr) -> Option<Object> {
        let key = Object::string(key)?;
        // SAFETY: Both are valid, and the result is owned.
        unsafe {
            Object::from_owned(IORegistryEntryCreateCFProperty(
                self.0,
                key.as_ptr(),
                ptr::null(),
                0,
            ))
        }
    }

    fn number(&self, key: &CStr) -> Option<i32> {
        self.property(key)?.to_i32()
    }

    fn text(&self, key: &CStr) -> String {
        let text = self.property(key).and_then(|text| text.to_text());
        text.unwrap_or_default()
    }

    fn id(&self) -> Option<u64> {
        let mut id = 0;
        // SAFETY: The entry is valid, and so is the pointer.
        let result = unsafe { IORegistryEntryGetRegistryEntryID(self.0, &mut id) };
        (result == SUCCESS).then_some(id)
    }

    fn parent(&self) -> Option<Self> {
        let mut parent = 0;
        // SAFETY: As above. The parent is owned.
        let result =
            unsafe { IORegistryEntryGetParentEntry(self.0, c"IOService".as_ptr(), &mut parent) };
        (result == SUCCESS).then(|| Self::new(parent)).flatten()
    }

    /// `read_usb_interface_from_hid_service_parent`.
    fn interface(&self) -> Option<u8> {
        const KEY: &CStr = c"bInterfaceNumber";
        if let Some(number) = self.number(KEY) {
            return Some(number as u8);
        }
        let mut parent = self.parent()?;
        for _ in 0..2 {
            if let Some(number) = parent.number(KEY) {
                return Some(number as u8);
            }
            parent = parent.parent()?;
        }
        parent.number(KEY).map(|number| number as u8)
    }

    /// The usage pages and usages, with the most important one first.
    fn usages(&self) -> Vec<(u16, u16)> {
        let page = self.number(c"PrimaryUsagePage").unwrap_or(0);
        let usage = self.number(c"PrimaryUsage").unwrap_or(0);
        let mut usages = vec![(page as u16, usage as u16)];
        let pairs = self.property(c"DeviceUsagePairs");
        for pair in pairs.map(|pairs| pairs.items()).unwrap_or_default() {
            let number = |key| pair.get(key)?.to_i32();
            if let Some(page) = number(c"DeviceUsagePage")
                && let Some(usage) = number(c"DeviceUsage")
            {
                usages.push((page as u16, usage as u16));
            }
        }
        usages
    }

    /// What this crate wants to know about a device. There are two if macOS
    /// can read it too.
    fn infos(&self) -> Vec<HidInfo> {
        let Some(registry_id) = self.id() else {
            return Vec::new();
        };
        let number = |key| self.number(key).unwrap_or(0) as u16;
        let id = (number(c"VendorID"), number(c"ProductID"));
        let usages = self.usages();
        let is_controller = usages
            .iter()
            .any(|&(page, usage)| is_controller_usage(id, page, usage));
        // `GetDeviceInfo` in SDL.
        let has_parts = matches!(usages[0], (1, 4 | 5 | 8)) && !XBOX_ONE_BLUETOOTH.contains(&id);
        if !is_controller && !has_parts {
            return Vec::new();
        }
        let mut version = number(c"VersionNumber");
        if id == XBOX_360_WIRED && version == 0 {
            // Steam makes up such ones. This tells them from real ones.
            let is_virtual = self.property(c"HIDVirtualDevice");
            if !is_virtual.is_some_and(|value| value.is_true()) {
                version = 1;
            }
        }
        let transport = self.text(c"Transport");
        let bus = if transport == "USB" {
            Bus::Usb
        } else if transport.starts_with("Bluetooth") {
            Bus::Bluetooth
        } else {
            Bus::Unknown
        };
        let info = HidInfo {
            path: format!("{HID_PREFIX}{registry_id}"),
            vendor_id: id.0,
            product_id: id.1,
            version,
            serial: self.text(c"SerialNumber"),
            manufacturer: self.text(c"Manufacturer"),
            product: self.text(c"Product"),
            bus,
            interface: (bus == Bus::Usb).then(|| self.interface()).flatten(),
            source: Source::Hid,
        };
        let parts = has_parts.then(|| HidInfo {
            path: format!("{PARTS_PREFIX}{registry_id}"),
            source: Source::IoKit,
            ..info.clone()
        });
        let info = is_controller.then_some(info);
        info.into_iter().chain(parts).collect()
    }
}

impl Drop for Entry {
    fn drop(&mut self) {
        // SAFETY: The reference is this one's own.
        unsafe { IOObjectRelease(self.0) };
    }
}

/// Goes through what an iterator still has.
fn entries(iterator: IoObject) -> impl Iterator<Item = Entry> {
    // SAFETY: The callers' iterators are valid, and the entries are owned.
    std::iter::from_fn(move || Entry::new(unsafe { IOIteratorNext(iterator) }))
}

fn matching_hid() -> io::Result<CFTypeRef> {
    // SAFETY: The name ends with a null.
    let matching = unsafe { IOServiceMatching(c"IOHIDDevice".as_ptr()) };
    if matching.is_null() {
        return Err(io::ErrorKind::OutOfMemory.into());
    }
    Ok(matching)
}

static CHANGES: AtomicU32 = AtomicU32::new(0);

extern "C" fn on_change(_: *mut c_void, iterator: IoObject) {
    // It only tells about more once it is empty.
    if entries(iterator).count() > 0 {
        CHANGES.fetch_add(1, Ordering::Relaxed);
    }
}

/// Has macOS tell about devices that come and go, for as long as the program
/// runs.
fn watch() -> io::Result<()> {
    // SAFETY: Nothing that is made here is ever released, and the callback only
    // uses the iterator that it gets. Each matching dictionary is consumed.
    unsafe {
        let port = IONotificationPortCreate(0);
        let queue = dispatch_queue_create(c"sdl3-cc-rs.devices".as_ptr(), ptr::null_mut());
        if port.is_null() || queue.is_null() {
            return Err(io::ErrorKind::OutOfMemory.into());
        }
        // `kIOFirstMatchNotification` and `kIOTerminatedNotification`.
        for kind in [c"IOServiceFirstMatch", c"IOServiceTerminate"] {
            let mut iterator = 0;
            check(IOServiceAddMatchingNotification(
                port,
                kind.as_ptr(),
                matching_hid()?,
                on_change,
                ptr::null_mut(),
                &mut iterator,
            ))?;
            // Those that are there already.
            entries(iterator).for_each(drop);
        }
        // From now on the callback may run.
        IONotificationPortSetDispatchQueue(port, queue);
    }
    Ok(())
}

pub(super) struct MacHid;

impl MacHid {
    pub fn new() -> Self {
        static WATCH: Once = Once::new();
        WATCH.call_once(|| {
            if let Err(err) = watch() {
                log::warn!("macOS won't tell about new controllers: {err}");
            }
        });
        Self
    }
}

impl HidBackend for MacHid {
    fn enumerate(&self) -> io::Result<Vec<HidInfo>> {
        let mut iterator = 0;
        // SAFETY: The dictionary is consumed, and the pointer is valid.
        check(unsafe { IOServiceGetMatchingServices(0, matching_hid()?, &mut iterator) })?;
        let Some(iterator) = Entry::new(iterator) else {
            return Ok(Vec::new());
        };
        Ok(entries(iterator.0)
            .flat_map(|entry| entry.infos())
            .collect())
    }

    fn open(&self, path: &str) -> io::Result<Arc<dyn HidDevice>> {
        if let Some(id) = path.strip_prefix(PARTS_PREFIX) {
            return Ok(Arc::new(PartsDevice::open(id)?));
        }
        let id = path.strip_prefix(HID_PREFIX);
        let id = id.ok_or(io::ErrorKind::InvalidInput)?;
        let (device, entry) = OpenDevice::open(id)?;
        let size = entry.number(c"MaxInputReportSize").unwrap_or(0);
        let size = usize::try_from(size).unwrap_or(0).clamp(1, 0x10000);
        Ok(Arc::new(MacDevice {
            reader: Reader::start(device, Some(size))?,
        }))
    }

    fn change_count(&self) -> u32 {
        CHANGES.load(Ordering::Relaxed)
    }
}

/// An `IOHIDDevice`, which is open.
struct OpenDevice(Object);

// SAFETY: HIDAPI and SDL use these from several threads too: reports are sent
// from any, and the callbacks only run on the one with the run loop.
unsafe impl Send for OpenDevice {}
// SAFETY: As above.
unsafe impl Sync for OpenDevice {}

impl OpenDevice {
    /// Opens the device with this number in the registry.
    fn open(id: &str) -> io::Result<(Self, Entry)> {
        let id = id.parse().map_err(|_| io::ErrorKind::InvalidInput)?;
        // SAFETY: The dictionary is consumed, and what comes back is owned.
        unsafe {
            let matching = IORegistryEntryIDMatching(id);
            if matching.is_null() {
                return Err(io::ErrorKind::OutOfMemory.into());
            }
            let entry = Entry::new(IOServiceGetMatchingService(0, matching));
            let entry = entry.ok_or(io::ErrorKind::NotFound)?;
            let device = Object::from_owned(IOHIDDeviceCreate(ptr::null(), entry.0));
            let device = device.ok_or(io::ErrorKind::NotFound)?;
            check(IOHIDDeviceOpen(device.as_ptr(), 0))?;
            Ok((Self(device), entry))
        }
    }

    fn as_ptr(&self) -> CFTypeRef {
        self.0.as_ptr()
    }
}

impl Drop for OpenDevice {
    fn drop(&mut self) {
        // SAFETY: It is open.
        unsafe { IOHIDDeviceClose(self.as_ptr(), 0) };
    }
}

/// What a device's thread and its users share.
#[derive(Default)]
struct Inbox {
    reports: Mutex<VecDeque<Vec<u8>>>,
    has_news: Condvar,
    is_gone: AtomicBool,
    should_stop: AtomicBool,
}

impl Inbox {
    fn set_gone(&self) {
        // With the lock, so that nobody starts to wait in between.
        let _reports = lock(&self.reports);
        self.is_gone.store(true, Ordering::Relaxed);
        self.has_news.notify_all();
    }

    fn check_present(&self) -> io::Result<()> {
        if self.is_gone.load(Ordering::Relaxed) {
            return Err(io::ErrorKind::BrokenPipe.into());
        }
        Ok(())
    }

    fn push(&self, report: &[u8]) {
        let mut reports = lock(&self.reports);
        if reports.len() >= MAX_WAITING {
            reports.pop_front();
        }
        reports.push_back(report.to_vec());
        self.has_news.notify_one();
    }

    fn read(&self, data: &mut [u8], timeout: Duration) -> io::Result<usize> {
        let mut reports = lock(&self.reports);
        if reports.is_empty() && !timeout.is_zero() {
            let result = self
                .has_news
                .wait_timeout_while(reports, timeout, |reports| {
                    reports.is_empty() && !self.is_gone.load(Ordering::Relaxed)
                });
            reports = result.unwrap_or_else(PoisonError::into_inner).0;
        }
        let Some(report) = reports.pop_front() else {
            return self.check_present().map(|()| 0);
        };
        let size = report.len().min(data.len());
        data[..size].copy_from_slice(&report[..size]);
        Ok(size)
    }
}

extern "C" fn on_report(
    context: *mut c_void,
    result: IoReturn,
    _: *mut c_void,
    _: u32,
    _: u32,
    report: *mut u8,
    length: CFIndex,
) {
    let length = usize::try_from(length).unwrap_or(0);
    if result != SUCCESS || report.is_null() || length == 0 {
        return;
    }
    // SAFETY: `Reader::run` keeps both for as long as this can be called.
    let (inbox, report) = unsafe {
        (
            &*context.cast::<Inbox>(),
            std::slice::from_raw_parts(report, length),
        )
    };
    inbox.push(report);
}

extern "C" fn on_removal(context: *mut c_void, _: IoReturn, _: *mut c_void) {
    // SAFETY: As in `on_report`.
    unsafe { &*context.cast::<Inbox>() }.set_gone();
}

/// A run loop, which others can stop.
struct RunLoop(Object);

// SAFETY: `CFRunLoopStop` may be called from any thread.
unsafe impl Send for RunLoop {}
// SAFETY: As above.
unsafe impl Sync for RunLoop {}

/// A thread with the run loop that a device needs.
struct Reader {
    device: Arc<OpenDevice>,
    inbox: Arc<Inbox>,
    run_loop: RunLoop,
    thread: Option<JoinHandle<()>>,
}

impl Reader {
    /// Returns once no report can be missed. Without a size, only the removal
    /// is noticed.
    fn start(device: OpenDevice, report_size: Option<usize>) -> io::Result<Self> {
        let device = Arc::new(device);
        let inbox = Arc::new(Inbox::default());
        let (sender, receiver) = mpsc::channel();
        let thread = thread::Builder::new().name("sdl3-cc-rs hid".to_owned());
        let thread = thread.spawn({
            let (device, inbox) = (device.clone(), inbox.clone());
            move || Self::run(&device, &inbox, report_size, &sender)
        })?;
        let run_loop = receiver
            .recv()
            .map_err(|_| io::Error::other("the reading thread has ended"))?;
        Ok(Self {
            device,
            inbox,
            run_loop,
            thread: Some(thread),
        })
    }

    /// `read_thread`.
    fn run(
        device: &OpenDevice,
        inbox: &Inbox,
        report_size: Option<usize>,
        started: &mpsc::Sender<RunLoop>,
    ) {
        let device = device.as_ptr();
        let context = ptr::from_ref(inbox).cast_mut().cast::<c_void>();
        // IOKit writes to it while the run loop runs, so it is only used
        // through this pointer.
        let size = report_size.unwrap_or(0);
        let buffer = Box::into_raw(vec![0u8; size].into_boxed_slice());
        let length = size as CFIndex;
        // SAFETY: The callbacks only run within `CFRunLoopRunInMode`, on this
        // thread. The buffer and the inbox are there until they are
        // unregistered, and nothing uses the buffer after that.
        unsafe {
            let current = CFRunLoopGetCurrent();
            let Some(run_loop) = Object::from_borrowed(current) else {
                drop(Box::from_raw(buffer));
                return;
            };
            if report_size.is_some() {
                IOHIDDeviceRegisterInputReportCallback(
                    device,
                    buffer.cast(),
                    length,
                    Some(on_report),
                    context,
                );
            }
            IOHIDDeviceRegisterRemovalCallback(device, Some(on_removal), context);
            IOHIDDeviceScheduleWithRunLoop(device, current, kCFRunLoopDefaultMode);
            let _ = started.send(RunLoop(run_loop));
            // It could be told to stop just before it runs, so it looks again
            // from time to time.
            while !inbox.should_stop.load(Ordering::Relaxed)
                && !inbox.is_gone.load(Ordering::Relaxed)
            {
                if CFRunLoopRunInMode(kCFRunLoopDefaultMode, 0.5, 0) == RUN_LOOP_FINISHED {
                    // The device isn't in the run loop anymore.
                    inbox.set_gone();
                }
            }
            if report_size.is_some() {
                IOHIDDeviceRegisterInputReportCallback(
                    device,
                    buffer.cast(),
                    length,
                    None,
                    context,
                );
            }
            IOHIDDeviceRegisterRemovalCallback(device, None, context);
            IOHIDDeviceUnscheduleFromRunLoop(device, current, kCFRunLoopDefaultMode);
            drop(Box::from_raw(buffer));
        }
    }
}

impl Drop for Reader {
    fn drop(&mut self) {
        self.inbox.should_stop.store(true, Ordering::Relaxed);
        // SAFETY: The run loop is kept by its reference.
        unsafe { CFRunLoopStop(self.run_loop.0.as_ptr()) };
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

/// A device whose own reports are read.
struct MacDevice {
    reader: Reader,
}

impl MacDevice {
    /// `set_report`.
    fn send(&self, kind: u32, data: &[u8]) -> io::Result<()> {
        let &id = data.first().ok_or(io::ErrorKind::InvalidInput)?;
        self.reader.inbox.check_present()?;
        // Without ids, the first byte isn't part of the report.
        let report = if id == 0 { &data[1..] } else { data };
        // SAFETY: The device is open, and the length is that of the report.
        check(unsafe {
            IOHIDDeviceSetReport(
                self.reader.device.as_ptr(),
                kind,
                id.into(),
                report.as_ptr(),
                report.len() as CFIndex,
            )
        })
    }
}

impl HidDevice for MacDevice {
    fn read(&self, data: &mut [u8], timeout: Duration) -> io::Result<usize> {
        self.reader.inbox.read(data, timeout)
    }

    fn write(&self, data: &[u8]) -> io::Result<()> {
        self.send(REPORT_OUTPUT, data)
    }

    /// `get_report`.
    fn feature_report(&self, data: &mut [u8]) -> io::Result<usize> {
        let &id = data.first().ok_or(io::ErrorKind::InvalidInput)?;
        self.reader.inbox.check_present()?;
        let skipped = usize::from(id == 0);
        let report = &mut data[skipped..];
        let mut length = report.len() as CFIndex;
        // SAFETY: The device is open, and the length is that of the buffer.
        check(unsafe {
            IOHIDDeviceGetReport(
                self.reader.device.as_ptr(),
                REPORT_FEATURE,
                id.into(),
                report.as_mut_ptr(),
                &mut length,
            )
        })?;
        let length = usize::try_from(length).unwrap_or(0).min(report.len());
        Ok(length + skipped)
    }

    fn send_feature_report(&self, data: &[u8]) -> io::Result<()> {
        self.send(REPORT_FEATURE, data)
    }
}

/// A device whose parts macOS knows. It makes the reports of
/// `drivers::generic`.
struct PartsDevice {
    reader: Reader,
    counts: [u8; 3],
    state: Mutex<PartsState>,
}

struct PartsState {
    parts: Vec<(Object, Element)>,
    waiting: VecDeque<[u8; REPORT_LENGTH]>,
}

// SAFETY: The elements are only used with the lock, and don't change.
unsafe impl Send for PartsState {}

/// One that is of use, before it has its number.
struct Found {
    object: Object,
    cookie: u32,
    usage: u32,
    range: (i32, i32),
}

/// `AddHIDElement`. The lists are for axes, buttons and hats.
fn find_parts(objects: Vec<Object>, found: &mut [Vec<Found>; 3]) {
    for object in objects {
        let element = object.as_ptr();
        // SAFETY: It is an element.
        unsafe {
            if !object.is(IOHIDElementGetTypeID()) {
                continue;
            }
            let kind = IOHIDElementGetType(element);
            if kind == ELEMENT_COLLECTION {
                let children = Object::from_borrowed(IOHIDElementGetChildren(element));
                if let Some(children) = children {
                    find_parts(children.items(), found);
                }
            }
            if !ELEMENT_INPUTS.contains(&kind) {
                continue;
            }
            let usage = IOHIDElementGetUsage(element);
            let Some(part) = elements::part(IOHIDElementGetUsagePage(element), usage) else {
                continue;
            };
            let list = &mut found[usize::from(part)];
            let cookie = IOHIDElementGetCookie(element);
            // Those in collections are there twice.
            if list.iter().any(|other| other.cookie == cookie) {
                continue;
            }
            let range = (
                IOHIDElementGetLogicalMin(element) as i32,
                IOHIDElementGetLogicalMax(element) as i32,
            );
            list.push(Found {
                object,
                cookie,
                usage,
                range,
            });
        }
    }
}

// They are the numbers of the lists.
const _: () = assert!(PART_AXIS == 0 && PART_BUTTON == 1 && PART_HAT == 2);

impl PartsDevice {
    fn open(id: &str) -> io::Result<Self> {
        let (device, entry) = OpenDevice::open(id)?;
        let number = |key| entry.number(key).unwrap_or(0) as u16;
        let id = (number(c"VendorID"), number(c"ProductID"));
        // SAFETY: The device is valid, and the array is owned.
        let elements = unsafe {
            Object::from_owned(IOHIDDeviceCopyMatchingElements(
                device.as_ptr(),
                ptr::null(),
                0,
            ))
        };
        let elements = elements.ok_or(io::ErrorKind::Unsupported)?;
        let mut found = [const { Vec::new() }; 3];
        find_parts(elements.items(), &mut found);
        for list in &mut found {
            list.sort_by_key(|part| part.usage);
            // The numbers are bytes.
            list.truncate(u8::MAX.into());
        }
        let counts = [0, 1, 2].map(|kind: usize| found[kind].len() as u8);
        let mut parts = Vec::new();
        for (kind, list) in (0..).zip(found) {
            for (index, part) in (0..).zip(list) {
                parts.push((part.object, Element::new(kind, index, part.range, id)));
            }
        }
        Ok(Self {
            reader: Reader::start(device, None)?,
            counts,
            state: Mutex::new(PartsState {
                parts,
                waiting: VecDeque::new(),
            }),
        })
    }

    /// `DARWIN_JoystickUpdate`: asks for all values.
    fn poll(&self, state: &mut PartsState) {
        for (object, element) in &mut state.parts {
            let mut value = ptr::null();
            // SAFETY: The element is of this device, which is open. The value
            // belongs to the element, and is used at once.
            let number = unsafe {
                let device = self.reader.device.as_ptr();
                if IOHIDDeviceGetValue(device, object.as_ptr(), &mut value) != SUCCESS
                    || value.is_null()
                {
                    continue;
                }
                IOHIDValueGetIntegerValue(value) as i32
            };
            state.waiting.extend(element.update(number));
        }
    }
}

impl HidDevice for PartsDevice {
    fn read(&self, data: &mut [u8], timeout: Duration) -> io::Result<usize> {
        self.reader.inbox.check_present()?;
        let mut state = lock(&self.state);
        if state.waiting.is_empty() {
            self.poll(&mut state);
        }
        if state.waiting.is_empty() && !timeout.is_zero() {
            thread::sleep(timeout);
            self.poll(&mut state);
        }
        let Some(report) = state.waiting.pop_front() else {
            return Ok(0);
        };
        let data = data.get_mut(..REPORT_LENGTH);
        data.ok_or(io::ErrorKind::InvalidInput)?
            .copy_from_slice(&report);
        Ok(REPORT_LENGTH)
    }

    fn write(&self, _: &[u8]) -> io::Result<()> {
        // SDL uses the ForceFeedback framework, which this doesn't have.
        Err(io::ErrorKind::Unsupported.into())
    }

    fn feature_report(&self, data: &mut [u8]) -> io::Result<usize> {
        let [axes, buttons, hats] = self.counts;
        match data.get_mut(..FEATURE_LENGTH) {
            Some(data) if data[0] == FEATURE_PARTS => {
                data.copy_from_slice(&[FEATURE_PARTS, axes, buttons, hats, 0]);
                Ok(FEATURE_LENGTH)
            }
            _ => Err(io::ErrorKind::InvalidInput.into()),
        }
    }
}

/// These run on Macs without any controller, so they show only that macOS
/// answers.
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn devices_can_be_listed() {
        let backend = MacHid::new();
        for info in backend.enumerate().unwrap() {
            assert!(info.path.starts_with(HID_PREFIX) || info.path.starts_with(PARTS_PREFIX));
        }
        assert!(backend.open("DevSrvsID:1").is_err());
        assert!(backend.open("IOKit:none").is_err());
        assert!(backend.open("else").is_err());
    }

    /// There is always something in the registry to read.
    #[test]
    fn properties_can_be_read() {
        // SAFETY: The name ends with a null, and the result is owned.
        let entry = unsafe {
            let matching = IOServiceMatching(c"IOPlatformExpertDevice".as_ptr());
            Entry::new(IOServiceGetMatchingService(0, matching))
        };
        let entry = entry.unwrap();
        assert!(entry.id().is_some());
        assert!(!entry.text(c"IOPlatformUUID").is_empty());
        assert!(entry.parent().is_some());
        assert_eq!(entry.number(c"VendorID"), None);
        assert_eq!(entry.usages(), [(0, 0)]);
    }

    #[test]
    fn reports_wait_to_be_read() {
        let inbox = Inbox::default();
        let mut data = [0; 2];
        assert_eq!(inbox.read(&mut data, Duration::ZERO).unwrap(), 0);
        assert_eq!(inbox.read(&mut data, Duration::from_millis(1)).unwrap(), 0);
        for number in 0..=MAX_WAITING {
            inbox.push(&[number as u8, 0, 0]);
        }
        inbox.set_gone();
        for number in 1..=MAX_WAITING {
            assert_eq!(inbox.read(&mut data, Duration::ZERO).unwrap(), 2);
            assert_eq!(data[0], number as u8);
        }
        assert!(inbox.read(&mut data, Duration::from_secs(9)).is_err());
    }
}
