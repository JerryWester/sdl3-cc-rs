//! Access to HID devices, SDL's `src/hidapi`.

use std::io;
use std::sync::Arc;
use std::time::Duration;

use crate::ids::{FLYDIGI_CONTROLLERS, VENDOR_VALVE};

#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
mod browser;
#[cfg(windows)]
mod directinput;
#[cfg(any(target_os = "macos", test))]
mod elements;
#[cfg(target_os = "linux")]
mod evdev;
#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "macos")]
mod macos;
#[cfg(windows)]
mod windows;
#[cfg(windows)]
mod xinput;

/// How a controller is connected.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum Bus {
    /// The system does not say.
    #[default]
    Unknown,
    /// A cable or a USB dongle.
    Usb,
    /// Bluetooth, both classic and low energy.
    Bluetooth,
}

/// What reads a device.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[allow(dead_code)] // Each system has its own.
pub(crate) enum Source {
    /// This crate, which gets the device's own reports.
    #[default]
    Hid,
    /// XInput. This has the kind of device, one of `XINPUT_DEVSUBTYPE_*`. The
    /// reports are those of `drivers::xinput`.
    XInput(u8),
    /// DirectInput. The reports are those of `drivers::generic`.
    DirectInput,
    /// Linux's evdev. This has the kind of connection, one of `BUS_*`. The
    /// reports are those of `drivers::evdev`.
    Evdev(u16),
    /// macOS's IOKit. The reports are those of `drivers::generic`.
    IoKit,
    /// A browser. This has the system that it runs on, and whether the browser
    /// knows what the parts are. The reports are those of `drivers::browser`.
    Browser(u8),
}

/// What enumeration tells about a HID device.
#[derive(Clone, Debug, Default)]
pub(crate) struct HidInfo {
    pub path: String,
    pub vendor_id: u16,
    pub product_id: u16,
    /// The device's release number.
    pub version: u16,
    pub serial: String,
    pub manufacturer: String,
    pub product: String,
    pub bus: Bus,
    /// Which part of a USB device this is, if it has several.
    pub interface: Option<u8>,
    pub source: Source,
}

/// The largest report of any supported controller, `USB_PACKET_LENGTH`.
pub(crate) const PACKET_LENGTH: usize = 64;

/// An open device. Reading and writing can happen on different threads.
pub(crate) trait HidDevice: Send + Sync {
    /// Reads one input report. The first byte is the report id if the device
    /// uses ids. `Ok(0)` means that none came within `timeout`.
    fn read(&self, data: &mut [u8], timeout: Duration) -> io::Result<usize>;

    /// Writes an output report. The first byte is the report id.
    fn write(&self, data: &[u8]) -> io::Result<()>;

    /// Reads the feature report whose id is in the first byte of `data`.
    fn feature_report(&self, data: &mut [u8]) -> io::Result<usize>;

    /// Sends a feature report. The first byte is the report id.
    fn send_feature_report(&self, _data: &[u8]) -> io::Result<()> {
        Err(io::ErrorKind::Unsupported.into())
    }
}

/// The HID devices of the system.
pub(crate) trait HidBackend: Send {
    /// The game controllers that are present.
    fn enumerate(&self) -> io::Result<Vec<HidInfo>>;

    fn open(&self, path: &str) -> io::Result<Arc<dyn HidDevice>>;

    /// A number that changes whenever devices come or go.
    fn change_count(&self) -> u32;
}

/// The backend of this platform.
pub(crate) fn system_backend() -> crate::Result<Box<dyn HidBackend>> {
    #[cfg(windows)]
    {
        Ok(Box::new(windows::WindowsHid::new()?))
    }
    #[cfg(target_os = "linux")]
    {
        Ok(Box::new(linux::LinuxHid::new()))
    }
    #[cfg(target_os = "macos")]
    {
        Ok(Box::new(macos::MacHid::new()))
    }
    #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
    {
        match browser::BrowserHid::new() {
            Ok(backend) => Ok(Box::new(backend)),
            Err(err) if err.kind() == io::ErrorKind::Unsupported => {
                Err(crate::Error::UnsupportedPlatform)
            }
            Err(err) => Err(err.into()),
        }
    }
    #[cfg(not(any(
        windows,
        target_os = "linux",
        target_os = "macos",
        all(target_arch = "wasm32", target_os = "unknown")
    )))]
    {
        Err(crate::Error::UnsupportedPlatform)
    }
}

/// Whether SDL would look at a device with this usage at all
/// (`SDL_HIDAPI_ShouldIgnoreDevice`). A usage page of 0 is an unknown one.
#[cfg_attr(
    not(any(windows, target_os = "linux", target_os = "macos")),
    allow(dead_code)
)]
pub(crate) fn is_controller_usage(id: (u16, u16), usage_page: u16, usage: u16) -> bool {
    const GENERIC_DESKTOP: u16 = 0x01;
    const MOUSE: u16 = 0x02;
    const JOYSTICK: u16 = 0x04;
    const GAMEPAD: u16 = 0x05;
    const MULTI_AXIS_CONTROLLER: u16 = 0x08;
    const KEYBOARD: u16 = 0x06;
    const FLYDIGI: u16 = 0xffa0;
    if FLYDIGI_CONTROLLERS.contains(&id) && usage_page != 0 {
        // What they have for other programs lacks some of the buttons.
        return usage_page == FLYDIGI;
    }
    if id.0 == VENDOR_VALVE {
        // The controller's own reports have a usage of Valve's.
        return usage_page != GENERIC_DESKTOP || !matches!(usage, MOUSE | KEYBOARD);
    }
    usage_page == 0
        || (usage_page == GENERIC_DESKTOP
            && matches!(usage, JOYSTICK | GAMEPAD | MULTI_AXIS_CONTROLLER))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keyboards_and_mice_are_no_controllers() {
        let is_controller_usage = |page, usage| super::is_controller_usage((1, 1), page, usage);
        assert!(is_controller_usage(1, 5));
        assert!(is_controller_usage(1, 4));
        assert!(is_controller_usage(0, 0));
        assert!(!is_controller_usage(1, 6));
        assert!(!is_controller_usage(1, 2));
        assert!(!is_controller_usage(0xff00, 5));
        assert!(super::is_controller_usage((VENDOR_VALVE, 1), 0xff00, 1));
        assert!(!super::is_controller_usage((VENDOR_VALVE, 1), 1, 2));
        assert!(!super::is_controller_usage((VENDOR_VALVE, 1), 1, 6));
        let flydigi = FLYDIGI_CONTROLLERS[0];
        assert!(super::is_controller_usage(flydigi, 0xffa0, 1));
        assert!(!super::is_controller_usage(flydigi, 1, 5));
    }
}

/// Devices for tests, which only say what the tests tell them to.
#[cfg(test)]
pub(crate) mod fake {
    use std::collections::{BTreeMap, VecDeque};
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};

    use super::*;

    /// What a device sends after it has got a report.
    type Answers = Box<dyn Fn(&[u8]) -> Vec<Vec<u8>> + Send>;

    #[derive(Default)]
    pub struct FakeDevice {
        reports: Mutex<VecDeque<Vec<u8>>>,
        feature: Mutex<Vec<u8>>,
        /// Those that depend on the id.
        features: Mutex<BTreeMap<u8, Vec<u8>>>,
        pub written: Mutex<Vec<Vec<u8>>>,
        pub features_sent: Mutex<Vec<Vec<u8>>>,
        pub is_gone: AtomicBool,
        answers: Mutex<Option<Answers>>,
    }

    impl FakeDevice {
        pub fn push(&self, report: &[u8]) {
            self.reports.lock().unwrap().push_back(report.to_vec());
        }

        pub fn answer(&self, answers: impl Fn(&[u8]) -> Vec<Vec<u8>> + Send + 'static) {
            *self.answers.lock().unwrap() = Some(Box::new(answers));
        }

        pub fn set_feature(&self, report: &[u8]) {
            *self.feature.lock().unwrap() = report.to_vec();
        }

        /// Sets the feature report with the id that is its first byte.
        pub fn set_feature_with_id(&self, report: &[u8]) {
            let mut features = self.features.lock().unwrap();
            features.insert(report[0], report.to_vec());
        }
    }

    impl HidDevice for FakeDevice {
        fn read(&self, data: &mut [u8], _: Duration) -> io::Result<usize> {
            if self.is_gone.load(Ordering::Relaxed) {
                return Err(io::ErrorKind::BrokenPipe.into());
            }
            let Some(report) = self.reports.lock().unwrap().pop_front() else {
                return Ok(0);
            };
            data[..report.len()].copy_from_slice(&report);
            Ok(report.len())
        }

        fn write(&self, data: &[u8]) -> io::Result<()> {
            self.written.lock().unwrap().push(data.to_vec());
            if let Some(answers) = &*self.answers.lock().unwrap() {
                self.reports.lock().unwrap().extend(answers(data));
            }
            Ok(())
        }

        fn feature_report(&self, data: &mut [u8]) -> io::Result<usize> {
            let features = self.features.lock().unwrap();
            let feature = self.feature.lock().unwrap();
            let feature = features.get(&data[0]).unwrap_or(&feature);
            data[..feature.len()].copy_from_slice(feature);
            Ok(feature.len())
        }

        fn send_feature_report(&self, data: &[u8]) -> io::Result<()> {
            self.features_sent.lock().unwrap().push(data.to_vec());
            Ok(())
        }
    }

    #[derive(Default)]
    pub struct FakeSystem {
        pub devices: Mutex<Vec<(HidInfo, Arc<FakeDevice>)>>,
        pub count: AtomicU32,
        pub opened: AtomicU32,
        /// Paths that can't be opened.
        pub forbidden: Mutex<Vec<String>>,
    }

    impl FakeSystem {
        pub fn plug(&self, info: HidInfo, device: &Arc<FakeDevice>) {
            self.devices.lock().unwrap().push((info, device.clone()));
            self.count.fetch_add(1, Ordering::Relaxed);
        }

        pub fn unplug(&self, path: &str) {
            let mut devices = self.devices.lock().unwrap();
            devices.retain(|(info, _)| info.path != path);
            self.count.fetch_add(1, Ordering::Relaxed);
        }
    }

    impl HidBackend for Arc<FakeSystem> {
        fn enumerate(&self) -> io::Result<Vec<HidInfo>> {
            let devices = self.devices.lock().unwrap();
            Ok(devices.iter().map(|(info, _)| info.clone()).collect())
        }

        fn open(&self, path: &str) -> io::Result<Arc<dyn HidDevice>> {
            self.opened.fetch_add(1, Ordering::Relaxed);
            if self
                .forbidden
                .lock()
                .unwrap()
                .iter()
                .any(|other| other == path)
            {
                return Err(io::ErrorKind::PermissionDenied.into());
            }
            let devices = self.devices.lock().unwrap();
            let device = devices.iter().find(|(info, _)| info.path == path);
            let (_, device) = device.ok_or(io::ErrorKind::NotFound)?;
            Ok(device.clone())
        }

        fn change_count(&self) -> u32 {
            self.count.load(Ordering::Relaxed)
        }
    }
}
