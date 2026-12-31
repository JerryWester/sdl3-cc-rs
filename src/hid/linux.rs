//! HID devices on Linux, which has them as `/dev/hidraw*`.
//!
//! Translated from HIDAPI's `linux/hid.c`, Copyright 2022 the libusb/hidapi
//! team, Alan Ott and Signal 11 Software, used under the BSD-style license in
//! `licenses/HIDAPI-BSD.txt`. This is an altered version. What differs most:
//!
//! - What udev tells is read from sysfs, so there is no need for libudev.
//! - Devices that are no controllers are skipped before their names are read.
//!
//! `evdev` has the controllers that Linux reads itself.

use std::cell::RefCell;
use std::ffi::{CString, c_int, c_ulong};
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::mem::size_of;
use std::os::fd::{AsRawFd, FromRawFd};
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime};

use super::{Bus, HidBackend, HidDevice, HidInfo, evdev, is_controller_usage};
use crate::ids::VENDOR_VALVE;

pub(super) const BUS_USB: u16 = 0x03;
pub(super) const BUS_BLUETOOTH: u16 = 0x05;
const BUS_I2C: u16 = 0x18;
const BUS_SPI: u16 = 0x1c;

/// How often to look for changes if Linux doesn't tell about them.
const LOOK_INTERVAL: Duration = Duration::from_secs(3);

/// The number of a control request, Linux's `_IOC`.
pub(super) const fn request(directions: Directions, group: u8, number: u8, size: usize) -> c_ulong {
    // These have other bits for historical reasons.
    const IS_OLD: bool = cfg!(any(
        target_arch = "mips",
        target_arch = "mips32r6",
        target_arch = "mips64",
        target_arch = "mips64r6",
        target_arch = "powerpc",
        target_arch = "powerpc64",
        target_arch = "sparc",
        target_arch = "sparc64"
    ));
    let directions = match (directions, IS_OLD) {
        (Directions::Read, false) => 2 << 30,
        (Directions::Write, false) => 1 << 30,
        (Directions::Both, false) => 3 << 30,
        (Directions::Read, true) => 2 << 29,
        (Directions::Write, true) => 4 << 29,
        (Directions::Both, true) => 6 << 29,
    };
    directions | (size as c_ulong) << 16 | (group as c_ulong) << 8 | number as c_ulong
}

#[derive(Clone, Copy)]
pub(super) enum Directions {
    Read,
    Write,
    Both,
}

/// Sends a control request.
///
/// # Safety
///
/// `data` has to be what the request expects.
pub(super) unsafe fn control<T>(file: &File, request: c_ulong, data: *mut T) -> io::Result<usize> {
    // SAFETY: The file is open, the rest is up to the caller. The request's
    // type depends on the C library.
    let result = unsafe { libc::ioctl(file.as_raw_fd(), request as _, data) };
    usize::try_from(result).map_err(|_| io::Error::last_os_error())
}

/// Whether there is something to read within the time. Fails if the device is
/// gone.
pub(super) fn wait(file: &File, timeout: Duration) -> io::Result<bool> {
    let mut poll = libc::pollfd {
        fd: file.as_raw_fd(),
        events: libc::POLLIN,
        revents: 0,
    };
    let timeout = timeout.as_micros().div_ceil(1000);
    let timeout = c_int::try_from(timeout).unwrap_or(c_int::MAX);
    // SAFETY: The pointer is to one valid `pollfd`.
    match unsafe { libc::poll(&mut poll, 1, timeout) } {
        0 => Ok(false),
        1 if poll.revents & (libc::POLLERR | libc::POLLHUP | libc::POLLNVAL) != 0 => {
            Err(io::ErrorKind::BrokenPipe.into())
        }
        1 => Ok(true),
        _ => match io::Error::last_os_error() {
            err if err.kind() == io::ErrorKind::Interrupted => Ok(false),
            err => Err(err),
        },
    }
}

/// The text of a file in sysfs, or an empty one.
pub(super) fn read_text(path: &Path) -> String {
    let data = fs::read(path).unwrap_or_default();
    String::from_utf8_lossy(&data).trim_end().to_owned()
}

pub(super) fn read_hex(path: &Path) -> Option<u16> {
    u16::from_str_radix(read_text(path).trim(), 16).ok()
}

/// The first directory from `path` upwards that has a file with this name.
pub(super) fn parent_with<'a>(path: &'a Path, name: &str) -> Option<&'a Path> {
    path.ancestors().find(|path| path.join(name).exists())
}

/// The names in a directory that are `prefix` and a number, ordered by it.
pub(super) fn numbered(directory: &Path, prefix: &str) -> Vec<String> {
    let mut names: Vec<_> = fs::read_dir(directory)
        .into_iter()
        .flatten()
        .filter_map(|entry| {
            let name = entry.ok()?.file_name().into_string().ok()?;
            Some((number(&name, prefix)?, name))
        })
        .collect();
    names.sort();
    names.into_iter().map(|(_, name)| name).collect()
}

fn number(name: &str, prefix: &str) -> Option<u32> {
    let digits = name.strip_prefix(prefix)?;
    let is_number = digits.bytes().all(|digit| digit.is_ascii_digit());
    digits.parse().ok().filter(|_| is_number)
}

/// The last part of a path to a device file.
fn file_name(path: &str) -> &str {
    path.rsplit('/').next().unwrap_or(path)
}

/// What a HID device's `uevent` tells.
#[derive(Debug, Default)]
struct Ids {
    bus: u16,
    vendor_id: u16,
    product_id: u16,
    name: String,
    serial: String,
}

impl Ids {
    /// `parse_uevent_info`.
    fn parse(text: &str) -> Option<Self> {
        let mut this = Self::default();
        let (mut has_ids, mut has_name, mut has_serial) = (false, false, false);
        for (key, value) in text.lines().filter_map(|line| line.split_once('=')) {
            match key {
                "HID_ID" => {
                    let mut numbers = value.split(':').map(|part| u32::from_str_radix(part, 16));
                    let mut next = || Some(numbers.next()?.ok()? as u16);
                    (this.bus, this.vendor_id, this.product_id) = (next()?, next()?, next()?);
                    has_ids = true;
                }
                "HID_NAME" => {
                    this.name = value.to_owned();
                    has_name = true;
                }
                "HID_UNIQ" => {
                    this.serial = value.to_owned();
                    has_serial = true;
                }
                _ => {}
            }
        }
        (has_ids && has_name && has_serial).then_some(this)
    }
}

/// The usage pages and usages of a device's outermost collections,
/// `get_next_hid_usage`. Without any collection, those of the whole device.
fn parse_usages(descriptor: &[u8]) -> Vec<(u16, u16)> {
    let mut usages = Vec::new();
    let mut page = None;
    let mut usage = None;
    let mut level = 0u32;
    let mut position = 0;
    while let Some(&key) = descriptor.get(position) {
        let (header, length) = if key & 0xf0 == 0xf0 {
            // A long item, which has its length in the next byte.
            let Some(&length) = descriptor.get(position + 1) else {
                return usages;
            };
            (3, length.into())
        } else {
            (1, [0, 1, 2, 4][usize::from(key & 3)])
        };
        let data = descriptor.get(position + header..position + header + length);
        let data = data.unwrap_or_default();
        let part = |start: usize| {
            let byte = |index: usize| data.get(index).copied().unwrap_or(0);
            u16::from_le_bytes([byte(start), byte(start + 1)])
        };
        match key & 0xfc {
            0x04 if level == 0 => page = Some(part(0)),
            0x08 if level == 0 => {
                usage = Some(part(0));
                if length == 4 {
                    page = Some(part(2));
                }
            }
            // The start and the end of a collection.
            0xa0 => level += 1,
            0xc0 if level > 0 => {
                level -= 1;
                if level == 0
                    && let (Some(page), Some(number)) = (page, usage)
                {
                    usages.push((page, number));
                    usage = None;
                }
            }
            _ => {}
        }
        position += header + length;
    }
    if usages.is_empty()
        && level == 0
        && let (Some(page), Some(usage)) = (page, usage)
    {
        usages.push((page, usage));
    }
    usages
}

pub(super) struct LinuxHid {
    /// `/`, or another directory in tests.
    root: PathBuf,
    changes: RefCell<Changes>,
}

impl LinuxHid {
    pub fn new() -> Self {
        Self::with_root("/".into())
    }

    fn with_root(root: PathBuf) -> Self {
        Self {
            changes: RefCell::new(Changes::new(root.join("dev"))),
            root,
        }
    }

    /// `create_device_info_for_device`.
    fn hidraw_info(&self, name: &str) -> Option<HidInfo> {
        let path = self.root.join("dev").join(name);
        if !path.exists() {
            return None;
        }
        let device = self.root.join("sys/class/hidraw").join(name).join("device");
        let device = device.canonicalize().ok()?;
        let ids = Ids::parse(&read_text(&device.join("uevent")))?;
        if ![BUS_USB, BUS_BLUETOOTH, BUS_I2C, BUS_SPI].contains(&ids.bus) {
            return None;
        }
        let id = (ids.vendor_id, ids.product_id);
        let descriptor = fs::read(device.join("report_descriptor")).unwrap_or_default();
        let usages = parse_usages(&descriptor);
        // Over Bluetooth, SDL doesn't look at what Valve's have.
        let is_controller = usages.is_empty()
            || (ids.bus == BUS_BLUETOOTH && ids.vendor_id == VENDOR_VALVE)
            || usages
                .iter()
                .any(|&(page, usage)| is_controller_usage(id, page, usage));
        if !is_controller {
            return None;
        }
        let mut info = HidInfo {
            path: path.to_str()?.to_owned(),
            vendor_id: ids.vendor_id,
            product_id: ids.product_id,
            serial: ids.serial,
            product: ids.name,
            ..Default::default()
        };
        if ids.bus == BUS_BLUETOOTH {
            info.bus = Bus::Bluetooth;
        } else if ids.bus == BUS_USB
            && let Some(usb) = parent_with(&device, "bcdDevice")
        {
            // One that a program has made up is not there.
            info.bus = Bus::Usb;
            info.manufacturer = read_text(&usb.join("manufacturer"));
            info.product = read_text(&usb.join("product"));
            info.version = read_hex(&usb.join("bcdDevice")).unwrap_or(0);
            let interface = parent_with(&device, "bInterfaceNumber");
            info.interface = interface
                .and_then(|interface| read_hex(&interface.join("bInterfaceNumber")))
                .map(|number| number as u8);
        }
        Some(info)
    }
}

impl HidBackend for LinuxHid {
    fn enumerate(&self) -> io::Result<Vec<HidInfo>> {
        let names = numbered(&self.root.join("sys/class/hidraw"), "hidraw");
        let names = names.iter();
        let mut infos: Vec<_> = names.filter_map(|name| self.hidraw_info(name)).collect();
        infos.extend(evdev::enumerate(&self.root));
        Ok(infos)
    }

    fn open(&self, path: &str) -> io::Result<Arc<dyn HidDevice>> {
        let name = file_name(path);
        if name.starts_with("event") {
            return Ok(Arc::new(evdev::EvdevDevice::open(&self.root, name)?));
        }
        let uevent = self.root.join("sys/class/hidraw").join(name);
        let ids = Ids::parse(&read_text(&uevent.join("device/uevent")));
        Ok(Arc::new(HidrawDevice {
            file: open_hidraw(path)?,
            is_valve_bluetooth: ids
                .is_some_and(|ids| (ids.bus, ids.vendor_id) == (BUS_BLUETOOTH, VENDOR_VALVE)),
        }))
    }

    fn change_count(&self) -> u32 {
        self.changes.borrow_mut().count()
    }
}

/// Opens a file, which a new device can need a moment for until udev has set
/// who may do so.
fn open_hidraw(path: &str) -> io::Result<File> {
    const ATTEMPTS: u32 = 50;
    let mut attempt = 1;
    loop {
        match OpenOptions::new().read(true).write(true).open(path) {
            Err(err) if err.kind() == io::ErrorKind::PermissionDenied && attempt < ATTEMPTS => {
                std::thread::sleep(Duration::from_millis(1));
                attempt += 1;
            }
            result => return result,
        }
    }
}

struct HidrawDevice {
    file: File,
    /// BlueZ up to 5.55 doesn't put the id in front of feature reports, and
    /// later ones have it there twice. Of all Bluetooth devices, SDL asks only
    /// Valve's for such reports.
    is_valve_bluetooth: bool,
}

/// Makes it so that the id is there once. `length` is how much was read.
fn fix_report_id(data: &mut [u8], id: u8, length: usize) -> usize {
    let length = length.min(data.len());
    if length > 1 && data[..2] == [id, id] {
        data.copy_within(1..length, 0);
        length - 1
    } else if length > 0 && data[0] != id {
        let length = (length + 1).min(data.len());
        data.copy_within(..length - 1, 1);
        data[0] = id;
        length
    } else {
        length
    }
}

impl HidDevice for HidrawDevice {
    fn read(&self, data: &mut [u8], timeout: Duration) -> io::Result<usize> {
        if !wait(&self.file, timeout)? {
            return Ok(0);
        }
        match (&self.file).read(data) {
            Err(err)
                if err.kind() == io::ErrorKind::WouldBlock
                    || err.raw_os_error() == Some(libc::EINPROGRESS) =>
            {
                Ok(0)
            }
            result => result,
        }
    }

    fn write(&self, data: &[u8]) -> io::Result<()> {
        (&self.file).write(data).map(drop)
    }

    fn feature_report(&self, data: &mut [u8]) -> io::Result<usize> {
        // HIDIOCGFEATURE
        let request = request(Directions::Both, b'H', 0x07, data.len());
        let id = data.first().copied().unwrap_or(0);
        // SAFETY: Linux writes at most as many bytes as the request says.
        let length = unsafe { control(&self.file, request, data.as_mut_ptr()) }?;
        if self.is_valve_bluetooth {
            return Ok(fix_report_id(data, id, length));
        }
        Ok(length)
    }

    fn send_feature_report(&self, data: &[u8]) -> io::Result<()> {
        const ATTEMPTS: u32 = 50;
        // HIDIOCSFEATURE
        let request = request(Directions::Both, b'H', 0x06, data.len());
        let mut attempt = 1;
        loop {
            // SAFETY: Linux only reads from the pointer, as many bytes as the
            // request says.
            match unsafe { control(&self.file, request, data.as_ptr().cast_mut()) } {
                Err(err) if err.kind() == io::ErrorKind::BrokenPipe && attempt < ATTEMPTS => {
                    attempt += 1;
                }
                result => return result.map(drop),
            }
        }
    }
}

/// Finds out when device files come, go or change who may open them.
struct Changes {
    /// `/dev`
    directory: PathBuf,
    count: u32,
    /// An inotify instance.
    events: Option<File>,
    /// Without one: when the last look was and what it has found.
    looked_at: Instant,
    modified: [Option<SystemTime>; 2],
}

impl Changes {
    fn new(directory: PathBuf) -> Self {
        let mut this = Self {
            directory,
            count: 0,
            events: None,
            looked_at: Instant::now(),
            modified: [None; 2],
        };
        // SAFETY: This has no pointers.
        let events = unsafe { libc::inotify_init1(libc::IN_NONBLOCK | libc::IN_CLOEXEC) };
        if events >= 0 {
            // SAFETY: The descriptor is new, so nothing else owns it.
            this.events = Some(unsafe { File::from_raw_fd(events) });
        }
        if let Err(err) = this.watch(&this.directory) {
            log::warn!("looking for gamepads by time, could not watch the directory: {err}");
            this.events = None;
        }
        // This one is only there while there are input devices.
        let _ = this.watch(&this.directory.join("input"));
        this.modified = this.modification_times();
        this
    }

    fn watch(&self, directory: &Path) -> io::Result<()> {
        let events = self.events.as_ref().ok_or(io::ErrorKind::Unsupported)?;
        let path = CString::new(directory.as_os_str().as_bytes())?;
        let mask = libc::IN_CREATE | libc::IN_DELETE | libc::IN_MOVE | libc::IN_ATTRIB;
        // SAFETY: The path ends with a zero.
        let result = unsafe { libc::inotify_add_watch(events.as_raw_fd(), path.as_ptr(), mask) };
        if result < 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }

    fn modification_times(&self) -> [Option<SystemTime>; 2] {
        [self.directory.clone(), self.directory.join("input")]
            .map(|path| fs::metadata(path).ok()?.modified().ok())
    }

    fn count(&mut self) -> u32 {
        let Some(mut events) = self.events.as_ref() else {
            if self.looked_at.elapsed() >= LOOK_INTERVAL {
                self.looked_at = Instant::now();
                let modified = self.modification_times();
                if modified != self.modified {
                    self.modified = modified;
                    self.count = self.count.wrapping_add(1);
                }
            }
            return self.count;
        };
        let mut has_changed = false;
        let mut has_input = false;
        let mut data = [0; 4096];
        while let Ok(length @ 1..) = events.read(&mut data) {
            for (mask, name) in parse_changes(&data[..length]) {
                has_input |= name == b"input";
                let name = str::from_utf8(name).unwrap_or_default();
                has_changed |= mask & libc::IN_Q_OVERFLOW != 0
                    || number(name, "event").is_some()
                    || number(name, "hidraw").is_some();
            }
        }
        if has_input {
            // It is new, and may have got files before this.
            let _ = self.watch(&self.directory.join("input"));
        }
        if has_changed || has_input {
            self.count = self.count.wrapping_add(1);
        }
        self.count
    }
}

/// The masks and names of `struct inotify_event`s.
fn parse_changes(mut data: &[u8]) -> Vec<(u32, &[u8])> {
    const HEADER: usize = size_of::<libc::inotify_event>();
    let mut changes = Vec::new();
    while let Some((header, rest)) = data.split_at_checked(HEADER) {
        let number = |start: usize| {
            let bytes = header[start..start + 4].try_into().unwrap_or_default();
            u32::from_ne_bytes(bytes)
        };
        let Some((name, rest)) = rest.split_at_checked(number(12) as usize) else {
            break;
        };
        // Zeros fill it up.
        let name = name.split(|&byte| byte == 0).next().unwrap_or_default();
        changes.push((number(4), name));
        data = rest;
    }
    changes
}

#[cfg(test)]
pub(super) mod tests {
    use std::os::unix::fs::symlink;
    use std::sync::atomic::{AtomicU32, Ordering};

    use super::*;

    /// A directory with made-up device files, which is deleted on drop.
    pub struct Root(pub PathBuf);

    impl Root {
        pub fn new() -> Self {
            static COUNT: AtomicU32 = AtomicU32::new(0);
            let number = COUNT.fetch_add(1, Ordering::Relaxed);
            let name = format!("sdl3-cc-rs-{}-{number}", std::process::id());
            let this = Self(std::env::temp_dir().join(name));
            this.directory("dev/input");
            this
        }

        fn directory(&self, path: &str) {
            fs::create_dir_all(self.0.join(path)).unwrap();
        }

        pub fn file(&self, path: &str, data: impl AsRef<[u8]>) {
            let path = self.0.join(path);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, data).unwrap();
        }

        /// Makes the link `path` to `target`.
        pub fn link(&self, path: &str, target: &str) {
            self.directory(target);
            let path = self.0.join(path);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            symlink(self.0.join(target), path).unwrap();
        }
    }

    impl Drop for Root {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    const GAMEPAD: [u8; 7] = [0x05, 0x01, 0x09, 0x05, 0xa1, 0x01, 0xc0];
    const MOUSE: [u8; 7] = [0x05, 0x01, 0x09, 0x02, 0xa1, 0x01, 0xc0];

    fn add_hidraw(root: &Root, name: &str, device: &str, ids: &str, descriptor: &[u8]) {
        root.file(&format!("dev/{name}"), "");
        root.link(&format!("sys/class/hidraw/{name}/device"), device);
        let uevent = format!("DRIVER=x\nHID_ID={ids}\nHID_NAME=A pad\nHID_UNIQ=e4:17\n");
        root.file(&format!("{device}/uevent"), uevent);
        root.file(&format!("{device}/report_descriptor"), descriptor);
    }

    #[test]
    fn usages_are_those_of_the_outermost_collections() {
        assert_eq!(parse_usages(&GAMEPAD), [(1, 5)]);
        assert_eq!(parse_usages(&[]), []);
        // Without a collection.
        assert_eq!(parse_usages(&GAMEPAD[..4]), [(1, 5)]);
        // One that doesn't end.
        assert_eq!(parse_usages(&GAMEPAD[..6]), []);
        let mut two = vec![0x05, 0x01, 0x09, 0x02, 0xa1, 0x01];
        // Another page and collection inside, and a long item.
        two.extend([
            0x05, 0x09, 0x09, 0x01, 0xa1, 0x00, 0xc0, 0xfe, 2, 0, 0xa1, 0xa1, 0xc0,
        ]);
        // A usage with its page.
        two.extend([0x0b, 0x01, 0x00, 0x00, 0xff, 0xa1, 0x01, 0xc0]);
        assert_eq!(parse_usages(&two), [(1, 2), (0xff00, 1)]);
    }

    #[test]
    fn hidraw_devices_are_found() {
        let root = Root::new();
        let usb = "sys/devices/usb1/1-2";
        root.file(&format!("{usb}/bcdDevice"), "0123\n");
        root.file(&format!("{usb}/manufacturer"), "Valve Software\n");
        root.file(&format!("{usb}/product"), "Steam Controller\n");
        root.file(&format!("{usb}/1-2:1.2/bInterfaceNumber"), "02\n");
        let device = format!("{usb}/1-2:1.2/0003:28DE:1205.0003");
        let valve = [0x06, 0xff, 0xff, 0x09, 0x01, 0xa1, 0x01, 0xc0];
        add_hidraw(&root, "hidraw10", &device, "0003:000028DE:00001205", &valve);
        let mouse = format!("{usb}/1-2:1.0/0003:28DE:1205.0001");
        add_hidraw(&root, "hidraw1", &mouse, "0003:000028DE:00001205", &MOUSE);
        let ids = "0005:00002DC8:00006012";
        add_hidraw(&root, "hidraw2", "sys/devices/uhid/a", ids, &GAMEPAD);
        let ids = "0003:00002DC8:00006012";
        add_hidraw(&root, "hidraw3", "sys/devices/uhid/b", ids, &GAMEPAD);
        // One of a bus that has no controllers, and one without a file.
        let ids = "0006:00002DC8:00006012";
        add_hidraw(&root, "hidraw4", "sys/devices/uhid/c", ids, &GAMEPAD);
        root.link("sys/class/hidraw/hidraw5/device", "sys/devices/uhid/a");

        let backend = LinuxHid::with_root(root.0.clone());
        let infos = backend.enumerate().unwrap();
        let [bluetooth, made_up, wired] = &infos[..] else {
            panic!("{infos:?}");
        };
        assert!(bluetooth.path.ends_with("/dev/hidraw2"));
        assert_eq!(bluetooth.bus, Bus::Bluetooth);
        assert_eq!(
            (bluetooth.vendor_id, bluetooth.product_id),
            (0x2dc8, 0x6012)
        );
        assert_eq!(bluetooth.product, "A pad");
        assert_eq!(bluetooth.serial, "e4:17");
        assert_eq!(bluetooth.interface, None);
        assert_eq!(made_up.bus, Bus::Unknown);
        assert_eq!(wired.bus, Bus::Usb);
        assert_eq!(wired.interface, Some(2));
        assert_eq!(wired.version, 0x123);
        assert_eq!(wired.manufacturer, "Valve Software");
        assert_eq!(wired.product, "Steam Controller");
    }

    #[test]
    fn report_ids_are_there_once() {
        let mut data = [1, 1, 5, 6];
        assert_eq!(fix_report_id(&mut data, 1, 4), 3);
        assert_eq!(data[..3], [1, 5, 6]);
        let mut data = [5, 6, 0, 0];
        assert_eq!(fix_report_id(&mut data, 1, 2), 3);
        assert_eq!(data[..3], [1, 5, 6]);
        let mut data = [5, 6];
        assert_eq!(fix_report_id(&mut data, 1, 2), 2);
        assert_eq!(data, [1, 5]);
        let mut data = [1, 5];
        assert_eq!(fix_report_id(&mut data, 1, 2), 2);
        assert_eq!(data, [1, 5]);
        assert_eq!(fix_report_id(&mut [], 1, 0), 0);
    }

    #[test]
    fn requests_have_the_kernels_numbers() {
        // From a C program for a usual processor.
        if cfg!(any(target_arch = "x86_64", target_arch = "aarch64")) {
            assert_eq!(request(Directions::Both, b'H', 7, 64), 0xc040_4807);
            assert_eq!(request(Directions::Read, b'E', 0x40, 24), 0x8018_4540);
            assert_eq!(request(Directions::Write, b'E', 0x80, 48), 0x4030_4580);
        }
    }

    #[test]
    fn device_files_are_watched() {
        let root = Root::new();
        fs::remove_dir(root.0.join("dev/input")).unwrap();
        let mut changes = Changes::new(root.0.join("dev"));
        assert!(changes.events.is_some());
        let count = changes.count();
        root.file("dev/tty1", "");
        assert_eq!(changes.count(), count);
        root.file("dev/hidraw0", "");
        assert_eq!(changes.count(), count + 1);
        assert_eq!(changes.count(), count + 1);
        root.directory("dev/input");
        assert_eq!(changes.count(), count + 2);
        root.file("dev/input/mouse0", "");
        assert_eq!(changes.count(), count + 2);
        root.file("dev/input/event3", "");
        assert_eq!(changes.count(), count + 3);
        // Now others may read it.
        let path = root.0.join("dev/input/event3");
        let mut permissions = fs::metadata(&path).unwrap().permissions();
        permissions.set_readonly(true);
        fs::set_permissions(&path, permissions).unwrap();
        assert_eq!(changes.count(), count + 4);
        fs::remove_file(path).unwrap();
        assert_eq!(changes.count(), count + 5);
        // Without inotify it takes a while.
        changes.events = None;
        root.file("dev/hidraw1", "");
        assert_eq!(changes.count(), count + 5);
        changes.looked_at -= LOOK_INTERVAL;
        assert_eq!(changes.count(), count + 6);
        changes.looked_at -= LOOK_INTERVAL;
        assert_eq!(changes.count(), count + 6);
    }
}
