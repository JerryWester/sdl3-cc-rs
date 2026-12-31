//! Controllers that Linux reads itself, `/dev/input/event*`.
//!
//! Translated from SDL's `SDL_sysjoystick.c` and `SDL_evdev_capabilities.c`
//! for Linux. This makes reports of the events, which `drivers::evdev` reads.
//! What udev tells is read from sysfs and udev's files, so there is no need for
//! libudev. No device is opened to find out what it is.

use std::collections::VecDeque;
use std::ffi::c_ulong;
use std::fs::{File, OpenOptions};
use std::io::{self, Read, Write};
use std::mem::size_of;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use super::linux::{
    BUS_BLUETOOTH, BUS_USB, Directions, control, numbered, parent_with, read_hex, read_text,
    request, wait,
};
use super::{Bus, HidDevice, HidInfo, Source};
use crate::drivers::evdev::code::*;
use crate::drivers::evdev::*;
use crate::ids::{VENDOR_MICROSOFT, VENDOR_NINTENDO};

const CLASS: &str = "sys/class/input";
const WII_REMOTE: (u16, u16) = (VENDOR_NINTENDO, 0x0306);

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// What kind of input device something is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Class {
    Joystick,
    /// Motion sensors.
    Sensors,
    Other,
}

impl Class {
    /// What udev has found out, if it runs. `device` is in sysfs.
    fn from_udev(root: &Path, device: &Path) -> Option<Self> {
        let number = read_text(&device.join("dev"));
        let text = read_text(&root.join(format!("run/udev/data/c{number}")));
        let has = |name: &str| {
            let mut lines = text.lines().filter_map(|line| line.strip_prefix("E:"));
            lines.any(|line| line.split_once('=') == Some((name, "1")))
        };
        if has("ID_INPUT_JOYSTICK") {
            Some(Self::Joystick)
        } else if has("ID_INPUT_ACCELEROMETER") {
            Some(Self::Sensors)
        } else {
            has("ID_INPUT").then_some(Self::Other)
        }
    }

    /// `SDL_EVDEV_GuessDeviceClass`.
    fn guess(device: &Path) -> Self {
        const POINTING_STICK: u16 = 5;
        const ACCELEROMETER: u16 = 6;
        const BUTTONPAD: u16 = 2;
        const SEMI_MT: u16 = 3;
        const TOPBUTTONPAD: u16 = 4;
        const BTN_1: u16 = 0x101;
        let bits = |name: &str| parse_bits(&read_text(&device.join(name)));
        let properties = bits("device/properties");
        if has_bit(&properties, ACCELEROMETER) {
            return Self::Sensors;
        }
        let others = [POINTING_STICK, BUTTONPAD, SEMI_MT, TOPBUTTONPAD];
        if others.iter().any(|&other| has_bit(&properties, other)) {
            return Self::Other;
        }
        let kinds = bits("device/capabilities/ev");
        if !has_bit(&kinds, EV_ABS) {
            return Self::Other;
        }
        let keys = bits("device/capabilities/key");
        let axes = bits("device/capabilities/abs");
        let has_all = |codes: [u16; 3]| codes.iter().all(|&code| has_bit(&axes, code));
        if !has_bit(&kinds, EV_KEY)
            && (has_all([ABS_X, ABS_Y, ABS_Z]) || has_all([ABS_RX, ABS_RY, ABS_RZ]))
        {
            return Self::Sensors;
        }
        let mut buttons = [BTN_JOYSTICK, BTN_SOUTH, BTN_1].into_iter();
        let mut others = [
            ABS_RX,
            ABS_RY,
            ABS_RZ,
            ABS_THROTTLE,
            ABS_RUDDER,
            ABS_WHEEL,
            ABS_GAS,
            ABS_BRAKE,
        ]
        .into_iter();
        if has_bit(&axes, ABS_X)
            && has_bit(&axes, ABS_Y)
            && (buttons.any(|code| has_bit(&keys, code)) || others.any(|code| has_bit(&axes, code)))
        {
            Self::Joystick
        } else {
            Self::Other
        }
    }

    fn of(root: &Path, device: &Path) -> Self {
        Self::from_udev(root, device).unwrap_or_else(|| Self::guess(device))
    }
}

/// Reads what sysfs has for bits: hexadecimal words, the highest first.
fn parse_bits(text: &str) -> Vec<u8> {
    let words = text.split_ascii_whitespace().rev();
    let words = words.map(|word| c_ulong::from_str_radix(word, 16).unwrap_or(0));
    words.flat_map(c_ulong::to_le_bytes).collect()
}

/// The joysticks in the order of their numbers.
pub(super) fn enumerate(root: &Path) -> Vec<HidInfo> {
    let names = numbered(&root.join(CLASS), "event");
    names.iter().filter_map(|name| info(root, name)).collect()
}

/// `IsJoystick`.
fn info(root: &Path, name: &str) -> Option<HidInfo> {
    let path = root.join("dev/input").join(name);
    let device = root.join(CLASS).join(name);
    if !path.exists() || Class::of(root, &device) != Class::Joystick {
        return None;
    }
    let id = |name: &str| read_hex(&device.join("device/id").join(name));
    let (vendor_id, product_id, mut version) = (id("vendor")?, id("product")?, id("version")?);
    let bus = id("bustype")?;

    // `FixupDeviceInfoForMapping`: The first firmware of the Xbox Elite Series
    // 2 has everything twice, so it needs another mapping.
    let keys = || parse_bits(&read_text(&device.join("device/capabilities/key")));
    if (vendor_id, product_id, version) == (VENDOR_MICROSOFT, 0x0b05, 0x0903)
        && has_bit(&keys(), BTN_TRIGGER_HAPPY)
    {
        version = 0x0902;
    }
    // Atari's have the firmware's version there.
    if vendor_id == 0x3250 && matches!(product_id, 0x1001 | 0x1002) {
        version = 0;
    }

    let mut serial = read_text(&device.join("device/uniq"));
    if serial.is_empty() && bus == BUS_USB {
        let device = device.join("device").canonicalize().unwrap_or_default();
        if let Some(usb) = parent_with(&device, "bcdDevice") {
            serial = read_text(&usb.join("serial"));
        }
    }
    Some(HidInfo {
        path: path.to_str()?.to_owned(),
        vendor_id,
        product_id,
        version,
        serial,
        product: read_text(&device.join("device/name")),
        bus: match bus {
            BUS_USB => Bus::Usb,
            BUS_BLUETOOTH => Bus::Bluetooth,
            _ => Bus::Unknown,
        },
        source: Source::Evdev(bus),
        ..Default::default()
    })
}

/// The motion sensors of the same controller, `GetSensor`.
fn find_sensors(root: &Path, name: &str) -> Option<PathBuf> {
    let class = root.join(CLASS);
    let serial = |name: &str| read_text(&class.join(name).join("device/uniq"));
    let own = serial(name);
    if own.is_empty() {
        return None;
    }
    let names = numbered(&class, "event").into_iter();
    let mut names = names.filter(|other| other != name && serial(other) == own);
    let name = names.find(|name| {
        let device = class.join(name);
        let id = |name: &str| read_hex(&device.join("device/id").join(name)).unwrap_or(0);
        // This one can have three, but SDL reads only one.
        Class::of(root, &device) == Class::Sensors && (id("vendor"), id("product")) != WII_REMOTE
    })?;
    Some(root.join("dev/input").join(name))
}

/// The name of the kernel's driver.
fn find_driver(root: &Path, name: &str) -> String {
    let device = root.join(CLASS).join(name).join("device");
    let device = device.canonicalize().unwrap_or_default();
    let driver = parent_with(&device, "driver")
        .and_then(|parent| parent.join("driver").canonicalize().ok())
        .and_then(|driver| Some(driver.file_name()?.to_str()?.to_owned()));
    driver.unwrap_or_default()
}

fn open_events(path: &Path, can_write: bool) -> io::Result<File> {
    let mut options = OpenOptions::new();
    options.read(true).write(can_write);
    options.custom_flags(libc::O_NONBLOCK).open(path)
}

/// Asks for bits, which Linux has in words.
fn read_bits(file: &File, number: u8, length: usize) -> io::Result<Vec<u8>> {
    let mut words: Vec<c_ulong> = vec![0; length.div_ceil(size_of::<c_ulong>())];
    let size = words.len() * size_of::<c_ulong>();
    let request = request(Directions::Read, b'E', number, size);
    // SAFETY: Linux writes at most as many bytes as the request says.
    unsafe { control(file, request, words.as_mut_ptr()) }?;
    let mut bits: Vec<_> = words.into_iter().flat_map(c_ulong::to_le_bytes).collect();
    bits.truncate(length);
    Ok(bits)
}

/// `EVIOCGBIT`: the codes that there are for a kind of events.
fn read_codes(file: &File, kind: u16, length: usize) -> io::Result<Vec<u8>> {
    read_bits(file, 0x20 + kind as u8, length)
}

fn read_axes(file: &File) -> io::Result<Vec<u8>> {
    let codes = read_codes(file, EV_ABS, AXIS_COUNT / 8)?;
    let mut data = vec![0; AXES_LENGTH];
    for (code, data) in (0..).zip(data.chunks_mut(AXIS_LENGTH)) {
        if !has_bit(&codes, code) {
            continue;
        }
        let mut numbers = [0i32; 6];
        // EVIOCGABS
        let number = 0x40 + code as u8;
        let request = request(Directions::Read, b'E', number, size_of_val(&numbers));
        // SAFETY: `struct input_absinfo` is six numbers.
        if unsafe { control(file, request, numbers.as_mut_ptr()) }.is_ok() {
            let [value, min, max, fuzz, flat, resolution] = numbers;
            data.copy_from_slice(
                &AxisInfo {
                    value,
                    min,
                    max,
                    fuzz,
                    flat,
                    resolution,
                }
                .to_bytes(),
            );
        }
    }
    Ok(data)
}

/// The time in `struct input_event`, which comes first.
const EVENT_TIME: usize = 2 * size_of::<c_ulong>();
const EVENT_LENGTH: usize = EVENT_TIME + 8;

type Report = [u8; REPORT_LENGTH];

/// Makes a report of a `struct input_event`.
fn make_report(stream: u8, event: &[u8]) -> Option<Report> {
    let &[a, b, c, d, ref value @ ..] = event.get(EVENT_TIME..EVENT_LENGTH)? else {
        return None;
    };
    let value = i32::from_ne_bytes(value.try_into().ok()?);
    let mut report = [stream; REPORT_LENGTH];
    report[1..3].copy_from_slice(&u16::from_ne_bytes([a, b]).to_le_bytes());
    report[3..5].copy_from_slice(&u16::from_ne_bytes([c, d]).to_le_bytes());
    report[5..].copy_from_slice(&value.to_le_bytes());
    Some(report)
}

/// Reads the events that are there.
fn read_events(mut file: &File, stream: u8, reports: &mut VecDeque<Report>) -> io::Result<()> {
    let mut data = [0; 32 * EVENT_LENGTH];
    match file.read(&mut data) {
        Ok(length) => {
            let (events, _) = data[..length].as_chunks::<EVENT_LENGTH>();
            let events = events.iter();
            reports.extend(events.filter_map(|event| make_report(stream, event)));
            Ok(())
        }
        Err(err)
            if matches!(
                err.kind(),
                io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted
            ) =>
        {
            Ok(())
        }
        Err(err) => Err(err),
    }
}

pub(super) struct EvdevDevice {
    file: File,
    can_write: bool,
    driver: String,
    sensor_path: Option<PathBuf>,
    /// Only open while they are turned on.
    sensors: Mutex<Option<File>>,
    reports: Mutex<VecDeque<Report>>,
    /// The id that Linux has given to the rumble.
    effect_id: Mutex<i16>,
}

impl EvdevDevice {
    /// Opens the device with a name such as `event5`.
    pub fn open(root: &Path, name: &str) -> io::Result<Self> {
        let path = root.join("dev/input").join(name);
        // Without the right to write there is only no rumble.
        let (file, can_write) = match open_events(&path, true) {
            Ok(file) => (file, true),
            Err(_) => (open_events(&path, false)?, false),
        };
        Ok(Self {
            file,
            can_write,
            driver: find_driver(root, name),
            sensor_path: find_sensors(root, name),
            sensors: Mutex::default(),
            reports: Mutex::default(),
            effect_id: Mutex::new(-1),
        })
    }

    fn open_sensors(&self) -> io::Result<File> {
        let path = self.sensor_path.as_ref().ok_or(io::ErrorKind::NotFound)?;
        open_events(path, false)
    }

    fn effects(&self) -> io::Result<Vec<u8>> {
        if !self.can_write {
            return Ok(vec![0; EFFECTS_LENGTH]);
        }
        read_codes(&self.file, EV_FF, EFFECTS_LENGTH)
    }
}

impl HidDevice for EvdevDevice {
    fn read(&self, data: &mut [u8], timeout: Duration) -> io::Result<usize> {
        let mut reports = lock(&self.reports);
        if reports.is_empty() {
            if !timeout.is_zero() {
                wait(&self.file, timeout)?;
            }
            read_events(&self.file, STREAM_MAIN, &mut reports)?;
        }
        if reports.is_empty() {
            let mut sensors = lock(&self.sensors);
            if let Some(file) = &*sensors
                && let Err(err) = read_events(file, STREAM_SENSORS, &mut reports)
            {
                log::debug!("lost the motion sensors: {err}");
                *sensors = None;
            }
        }
        let Some(report) = reports.pop_front() else {
            return Ok(0);
        };
        let data = data
            .get_mut(..REPORT_LENGTH)
            .ok_or(io::ErrorKind::InvalidInput)?;
        data.copy_from_slice(&report);
        Ok(REPORT_LENGTH)
    }

    /// `LINUX_JoystickRumble`. The report is a 0 and both strengths.
    fn write(&self, data: &[u8]) -> io::Result<()> {
        const FF_PERIODIC: u16 = 0x51;
        let &[_, a, b, c, d] = data else {
            return Err(io::ErrorKind::InvalidInput.into());
        };
        let (low, high) = (u16::from_le_bytes([a, b]), u16::from_le_bytes([c, d]));
        let effects = self.effects()?;
        // SAFETY: It consists of numbers, for which 0 is fine.
        let mut effect: libc::ff_effect = unsafe { std::mem::zeroed() };
        // What the end of the structure has depends on the kind of effect.
        let numbers = if has_bit(&effects, FF_RUMBLE) {
            effect.type_ = FF_RUMBLE;
            [low, high, 0]
        } else if has_bit(&effects, FF_SINE) {
            effect.type_ = FF_PERIODIC;
            // The wave's form, period and strength.
            [FF_SINE, 0, (low / 2 + high / 2) / 2]
        } else {
            return Err(io::ErrorKind::Unsupported.into());
        };
        // SAFETY: The part has room for more than three numbers.
        unsafe { (&raw mut effect.u).cast::<[u16; 3]>().write(numbers) };
        effect.replay.length = u16::MAX;
        let mut id = lock(&self.effect_id);
        effect.id = *id;
        // EVIOCSFF
        let request = request(Directions::Write, b'E', 0x80, size_of::<libc::ff_effect>());
        // SAFETY: The request takes a `struct ff_effect`, and sets its id.
        if unsafe { control(&self.file, request, &raw mut effect) }.is_err() {
            // Linux may have lost it.
            effect.id = -1;
            // SAFETY: As above.
            unsafe { control(&self.file, request, &raw mut effect) }?;
        }
        *id = effect.id;
        let mut event = [0; EVENT_LENGTH];
        let parts = &mut event[EVENT_TIME..];
        parts[..2].copy_from_slice(&EV_FF.to_ne_bytes());
        parts[2..4].copy_from_slice(&effect.id.to_ne_bytes());
        parts[4..].copy_from_slice(&1i32.to_ne_bytes());
        (&self.file).write(&event).map(drop)
    }

    fn feature_report(&self, data: &mut [u8]) -> io::Result<usize> {
        let (id, data) = data.split_first_mut().ok_or(io::ErrorKind::InvalidInput)?;
        let answer = match *id {
            FEATURE_KEYS => read_codes(&self.file, EV_KEY, KEYS_LENGTH)?,
            FEATURE_EFFECTS => self.effects()?,
            FEATURE_AXES => read_axes(&self.file)?,
            FEATURE_SENSOR_AXES => match &*lock(&self.sensors) {
                Some(file) => read_axes(file)?,
                None => read_axes(&self.open_sensors()?)?,
            },
            // EVIOCGKEY
            FEATURE_PRESSED => read_bits(&self.file, 0x18, KEYS_LENGTH)?,
            FEATURE_DRIVER => self.driver.clone().into_bytes(),
            _ => return Err(io::ErrorKind::Unsupported.into()),
        };
        let length = answer.len().min(data.len());
        data[..length].copy_from_slice(&answer[..length]);
        Ok(1 + length)
    }

    fn send_feature_report(&self, data: &[u8]) -> io::Result<()> {
        let &[FEATURE_SENSORS_ON, is_enabled] = data else {
            return Err(io::ErrorKind::Unsupported.into());
        };
        let mut sensors = lock(&self.sensors);
        if is_enabled == 0 {
            *sensors = None;
        } else if sensors.is_none() {
            *sensors = Some(self.open_sensors()?);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::super::linux::tests::Root;
    use super::*;

    /// Turns numbers of bits into what sysfs has for them.
    fn bits(numbers: &[u16]) -> String {
        const BITS: u16 = c_ulong::BITS as u16;
        let count = numbers.iter().max().map_or(1, |max| max / BITS + 1);
        let words = (0..count).rev().map(|word| {
            let numbers = numbers.iter().filter(|&&number| number / BITS == word);
            let word = numbers.fold(0, |word, number| word | (1 as c_ulong) << (number % BITS));
            format!("{word:x}")
        });
        words.collect::<Vec<_>>().join(" ") + "\n"
    }

    struct Device<'a> {
        name: &'a str,
        ids: [&'a str; 4],
        uniq: &'a str,
        kinds: &'a [u16],
        keys: &'a [u16],
        axes: &'a [u16],
    }

    fn add(root: &Root, name: &str, parent: &str, device: &Device<'_>) {
        root.file(&format!("dev/input/{name}"), "");
        let input = format!("{parent}/input/{name}");
        root.link(&format!("{CLASS}/{name}/device"), &input);
        root.file(&format!("{CLASS}/{name}/dev"), format!("13:{name}\n"));
        root.file(&format!("{input}/name"), format!("{}\n", device.name));
        root.file(&format!("{input}/uniq"), format!("{}\n", device.uniq));
        for (name, id) in ["bustype", "vendor", "product", "version"]
            .iter()
            .zip(device.ids)
        {
            root.file(&format!("{input}/id/{name}"), format!("{id}\n"));
        }
        let capabilities = [
            ("ev", device.kinds),
            ("key", device.keys),
            ("abs", device.axes),
        ];
        for (name, numbers) in capabilities {
            root.file(&format!("{input}/capabilities/{name}"), bits(numbers));
        }
        root.file(&format!("{input}/properties"), "0\n");
    }

    const PAD: Device<'static> = Device {
        name: "Microsoft X-Box 360 pad",
        ids: ["0003", "045e", "028e", "0114"],
        uniq: "",
        kinds: &[EV_SYN, EV_KEY, EV_ABS, EV_FF],
        keys: &[BTN_SOUTH, BTN_EAST],
        axes: &[ABS_X, ABS_Y, ABS_RX, ABS_RY],
    };

    #[test]
    fn bits_are_read_from_the_end() {
        let text = bits(&[1, 0x130, 0x2ff]);
        let parsed = parse_bits(&text);
        assert!((0..0x400).all(|code| has_bit(&parsed, code) == [1, 0x130, 0x2ff].contains(&code)));
        assert!(!has_bit(&parse_bits(""), 0));
    }

    #[test]
    fn joysticks_are_found() {
        let root = Root::new();
        let usb = "sys/devices/usb1/1-2";
        root.file(&format!("{usb}/bcdDevice"), "0114\n");
        root.file(&format!("{usb}/serial"), "08AB\n");
        let interface = format!("{usb}/1-2:1.0");
        root.link(&format!("{interface}/driver"), "sys/bus/usb/drivers/xpad");
        add(&root, "event11", &interface, &PAD);

        let sensors = Device {
            name: "Wireless Controller Motion Sensors",
            ids: ["0005", "054c", "09cc", "8100"],
            uniq: "a0:b1",
            kinds: &[EV_SYN, EV_ABS],
            keys: &[],
            axes: &[ABS_X, ABS_Y, ABS_Z, ABS_RX, ABS_RY, ABS_RZ],
        };
        add(&root, "event2", "sys/devices/uhid/a", &sensors);
        let pad = Device {
            name: "Wireless Controller",
            kinds: PAD.kinds,
            keys: PAD.keys,
            ..sensors
        };
        add(&root, "event3", "sys/devices/uhid/a", &pad);
        let mouse = Device {
            name: "A mouse",
            keys: &[0x110],
            axes: &[ABS_X, ABS_Y],
            ..pad
        };
        add(&root, "event4", "sys/devices/uhid/b", &mouse);
        // Only udev knows better.
        add(&root, "event5", "sys/devices/uhid/c", &pad);
        root.file("run/udev/data/c13:event5", "E:ID_INPUT=1\nE:ID_INPUT_KEY=1");
        let odd = Device {
            name: "Odd",
            ids: ["0003", "3250", "1001", "0123"],
            ..mouse
        };
        add(&root, "event6", "sys/devices/uhid/d", &odd);
        root.file(
            "run/udev/data/c13:event6",
            "I:5\nE:ID_INPUT=1\nE:ID_INPUT_JOYSTICK=1\n",
        );

        let infos = enumerate(&root.0);
        let names: Vec<_> = infos.iter().map(|info| info.product.as_str()).collect();
        assert_eq!(names, ["Wireless Controller", "Odd", PAD.name]);
        assert!(infos[0].path.ends_with("/dev/input/event3"));
        assert_eq!(infos[0].source, Source::Evdev(5));
        assert_eq!(infos[0].bus, Bus::Bluetooth);
        assert_eq!(infos[0].serial, "a0:b1");
        assert_eq!(infos[1].version, 0);
        assert_eq!((infos[2].vendor_id, infos[2].product_id), (0x045e, 0x028e));
        assert_eq!(infos[2].version, 0x114);
        assert_eq!(infos[2].serial, "08AB");
        assert_eq!(infos[2].bus, Bus::Usb);

        let sensors = find_sensors(&root.0, "event3").unwrap();
        assert!(sensors.ends_with("dev/input/event2"));
        assert_eq!(find_sensors(&root.0, "event11"), None);
        assert_eq!(find_driver(&root.0, "event11"), "xpad");
        assert_eq!(find_driver(&root.0, "event3"), "");
    }

    #[test]
    fn events_become_reports() {
        let mut event = [0xee; EVENT_LENGTH];
        event[EVENT_TIME..][..2].copy_from_slice(&EV_ABS.to_ne_bytes());
        event[EVENT_TIME + 2..][..2].copy_from_slice(&ABS_RY.to_ne_bytes());
        event[EVENT_TIME + 4..].copy_from_slice(&(-2i32).to_ne_bytes());
        let report = make_report(STREAM_SENSORS, &event);
        assert_eq!(report, Some([1, 3, 0, 4, 0, 0xfe, 0xff, 0xff, 0xff]));
        assert_eq!(make_report(0, &event[1..]), None);
    }
}
