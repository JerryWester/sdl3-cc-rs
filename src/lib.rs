//! SDL3's game controller code in native Rust. Building it needs no C or C++
//! toolchain.
//!
//! This is a port of parts of SDL 3.4.22, not the original. It talks to many
//! controllers directly over HID, so it knows parts of them that the system
//! doesn't, such as the buttons on the back. The system reads the others: on
//! Windows with XInput those that behave like an Xbox controller and with
//! DirectInput the rest, on Linux with evdev all of them, and on macOS with
//! IOKit all but Xbox controllers with a cable. In a browser, its Gamepad API
//! reads all of them. On other systems
//! [`Gamepads::new`] returns [`Error::UnsupportedPlatform`].
//!
//! ```no_run
//! use std::time::Duration;
//! use sdl3_cc_rs::{Axis, Button, EventKind, Gamepads};
//!
//! let mut gamepads = Gamepads::new()?;
//! loop {
//!     // Once per frame.
//!     gamepads.update();
//!     while let Some(event) = gamepads.next_event() {
//!         if let EventKind::Button { button: Button::South, pressed: true } = event.kind {
//!             if let Some(gamepad) = gamepads.get_mut(event.gamepad) {
//!                 let _ = gamepad.rumble(0x8000, 0x8000, Duration::from_millis(200));
//!             }
//!         }
//!     }
//!     for gamepad in gamepads.iter() {
//!         let _speed = gamepad.axis_f32(Axis::LeftX);
//!     }
//! #   break;
//! }
//! # Ok::<(), sdl3_cc_rs::Error>(())
//! ```

use std::fmt;
use std::io;
use std::time::Duration;
// The standard library's has no clock in browsers.
#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
use std::time::Instant;
#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
use web_time::Instant;

mod drivers;
mod gamepad;
mod guid;
mod hid;
mod ids;
mod ignore;
mod joystick;
mod mapping;
mod models;
mod names;
mod rumble;
mod setup;
mod types;

use gamepad::Events;
use hid::{HidBackend, HidInfo, Source};
use mapping::MappingDb;
use rumble::Rumbler;

pub use gamepad::{Gamepad, GamepadId};
pub use guid::Guid;
pub use hid::Bus;
pub use joystick::{Joystick, hat};
pub use setup::{MappingSetup, SetupAnswer, SetupPart};
pub use types::{Axis, Battery, Button, ButtonLabel, Finger, GamepadKind, PowerState, Sensor};

/// This system's name in SDL's mappings.
pub(crate) const PLATFORM: &str = if cfg!(windows) {
    "Windows"
} else if cfg!(target_os = "macos") {
    "macOS"
} else if cfg!(target_arch = "wasm32") {
    "Emscripten"
} else {
    "Linux"
};

/// What can go wrong.
#[derive(Debug)]
#[non_exhaustive]
pub enum Error {
    /// There is no code for this operating system yet.
    UnsupportedPlatform,
    /// The controller can't do that.
    Unsupported,
    /// A mapping that SDL would not understand either.
    InvalidMapping(String),
    /// The system has reported an error.
    Io(io::Error),
}

type Result<T> = std::result::Result<T, Error>;

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnsupportedPlatform => f.write_str("this system is not supported yet"),
            Self::Unsupported => f.write_str("the controller can't do this"),
            Self::InvalidMapping(mapping) => write!(f, "invalid gamepad mapping: {mapping}"),
            Self::Io(err) => err.fmt(f),
        }
    }
}

impl std::error::Error for Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io(err) => Some(err),
            _ => None,
        }
    }
}

impl From<io::Error> for Error {
    fn from(err: io::Error) -> Self {
        Self::Io(err)
    }
}

/// Something that has happened to a controller.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Event {
    /// The controller.
    pub gamepad: GamepadId,
    /// When the [`Gamepads::update`] that found out ran, counted from
    /// [`Gamepads::new`].
    pub time: Duration,
    /// What has happened.
    pub kind: EventKind,
}

/// What has happened to a controller.
#[derive(Clone, Copy, Debug, PartialEq)]
#[non_exhaustive]
pub enum EventKind {
    /// It has been connected, or was already at the start.
    Added,
    /// It is gone. [`Gamepads::get`] doesn't find it anymore. Before this come
    /// events that let go of all that was pressed.
    Removed,
    /// [`Gamepads::add_mapping`] has changed what its parts mean.
    Remapped,
    /// A button has been pressed or released.
    Button {
        /// The button.
        button: Button,
        /// Whether it is pressed now.
        pressed: bool,
    },
    /// A stick or trigger has moved.
    Axis {
        /// The direction or trigger.
        axis: Axis,
        /// Its new position, see [`Axis`] for the range.
        value: i16,
    },
    /// A sensor that is turned on has a new value.
    Sensor {
        /// The sensor.
        sensor: Sensor,
        /// The value, see [`Sensor`].
        data: [f32; 3],
        /// When it was measured, by a clock that is only good for the time
        /// between two events of the same controller.
        sensor_time: Duration,
    },
    /// A finger has touched a touchpad, moved on it or left it.
    Touch {
        /// The touchpad's number. If there are two, 0 is the left one.
        touchpad: usize,
        /// The finger's number, which it has until it leaves.
        finger: usize,
        /// Where it is now.
        state: Finger,
    },
    /// The battery's state has changed.
    Battery(Battery),
    /// A joystick axis has moved. Only with [`Gamepads::set_raw_events`], as
    /// the next two.
    RawAxis {
        /// Its number.
        axis: usize,
        /// Its new position.
        value: i16,
    },
    /// A joystick button has been pressed or released.
    RawButton {
        /// Its number.
        button: usize,
        /// Whether it is pressed now.
        pressed: bool,
    },
    /// A joystick hat has moved.
    RawHat {
        /// Its number.
        hat: usize,
        /// Its new directions, see [`hat`].
        value: u8,
    },
}

/// What to do with a device that the system has.
enum State {
    Open(Box<Gamepad>),
    /// A dongle without a controller.
    Waiting(Box<Gamepad>),
    /// Something that its driver can't read.
    Unsupported,
    /// It could not be opened, or has stopped to answer. The next change of
    /// the system's devices is a reason to try again.
    Failed,
}

struct Device {
    /// Two for a pair of Joy-Cons.
    paths: Vec<String>,
    state: State,
}

/// All connected controllers.
///
/// Every controller that this crate knows is opened when it is found. While it
/// is open, other programs can still use it.
pub struct Gamepads {
    backend: Box<dyn HidBackend>,
    /// The backend's count at the last look for devices.
    change_count: u32,
    devices: Vec<Device>,
    last_id: u32,
    mappings: MappingDb,
    rumbler: Rumbler,
    events: Events,
    accepts_input: bool,
    pairs_joycons: bool,
    epoch: Instant,
}

impl fmt::Debug for Gamepads {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_list().entries(self.iter()).finish()
    }
}

impl Gamepads {
    /// Finds the controllers that are connected. Each has an
    /// [`EventKind::Added`] waiting.
    ///
    /// # Errors
    ///
    /// [`Error::UnsupportedPlatform`] anywhere but on Windows, Linux, macOS and
    /// the main thread of a browser, or [`Error::Io`] if Windows doesn't tell
    /// about devices.
    pub fn new() -> Result<Self> {
        Ok(Self::with_backend(hid::system_backend()?))
    }

    fn with_backend(backend: Box<dyn HidBackend>) -> Self {
        let mut this = Self {
            change_count: backend.change_count(),
            backend,
            devices: Vec::new(),
            last_id: 0,
            mappings: MappingDb::with_known(),
            rumbler: Rumbler::default(),
            events: Events::default(),
            accepts_input: true,
            pairs_joycons: true,
            epoch: Instant::now(),
        };
        this.find_devices(Duration::ZERO);
        this.pair_joycons(Duration::ZERO);
        this
    }

    /// Reads all controllers and looks for new ones. Call this once per frame,
    /// then read the events.
    ///
    /// This doesn't wait for input. It can take up to half a second when a
    /// controller has just been connected, as in SDL.
    pub fn update(&mut self) {
        self.update_at(self.epoch.elapsed());
    }

    fn update_at(&mut self, now: Duration) {
        // One that is charged from this computer is often still connected over
        // Bluetooth too.
        let wired: Vec<_> = self
            .iter()
            .filter(|gamepad| gamepad.bus() == Bus::Usb)
            .flat_map(addresses)
            .collect();
        let is_double = |gamepad: &Gamepad| {
            gamepad.bus() == Bus::Bluetooth
                && addresses(gamepad).any(|address| wired.contains(&address))
        };
        let mut players: Vec<_> = self.iter().map(Gamepad::player).collect();
        let mut halves = Vec::new();
        for device in &mut self.devices {
            device.state = match std::mem::replace(&mut device.state, State::Failed) {
                State::Open(mut gamepad) => match gamepad.update(now, &mut self.events) {
                    Ok(()) if gamepad.is_connected() && !is_double(&gamepad) => {
                        State::Open(gamepad)
                    }
                    Ok(()) => {
                        log::info!("the gamepad {:?} has been disconnected", gamepad.name());
                        remove(&mut gamepad, now, &mut self.events);
                        halves.append(&mut gamepad.take_halves());
                        State::Waiting(gamepad)
                    }
                    Err(err) => {
                        log::info!("lost the gamepad {:?}: {err}", gamepad.name());
                        remove(&mut gamepad, now, &mut self.events);
                        State::Failed
                    }
                },
                State::Waiting(mut gamepad) => match gamepad.wait(now) {
                    // One that is silent may only seem to be there.
                    Ok(true) if gamepad.is_connected() && !is_double(&gamepad) => {
                        let player = first_free(&players);
                        players.push(player);
                        self.last_id += 1;
                        let id = GamepadId(self.last_id);
                        gamepad.renew(id, player, &self.mappings, self.accepts_input);
                        log::info!("found the gamepad {gamepad:?}");
                        self.events.push(id, now, EventKind::Added);
                        State::Open(gamepad)
                    }
                    Ok(_) => State::Waiting(gamepad),
                    Err(err) => {
                        log::info!("lost a dongle: {err}");
                        State::Failed
                    }
                },
                state => state,
            };
        }
        self.add_halves(halves);
        let count = self.backend.change_count();
        if self.change_count != count {
            self.change_count = count;
            self.find_devices(now);
        }
        self.pair_joycons(now);
    }

    /// The oldest event that hasn't been read yet.
    pub fn next_event(&mut self) -> Option<Event> {
        self.events.queue.pop_front()
    }

    /// All controllers, in the order in which they were connected.
    pub fn iter(&self) -> impl Iterator<Item = &Gamepad> {
        self.devices
            .iter()
            .filter_map(|device| match &device.state {
                State::Open(gamepad) => Some(&**gamepad),
                _ => None,
            })
    }

    /// All controllers, to change something about them.
    pub fn iter_mut(&mut self) -> impl Iterator<Item = &mut Gamepad> {
        let devices = self.devices.iter_mut();
        devices.filter_map(|device| match &mut device.state {
            State::Open(gamepad) => Some(&mut **gamepad),
            _ => None,
        })
    }

    /// The controller with this id, if it is still connected.
    pub fn get(&self, id: GamepadId) -> Option<&Gamepad> {
        self.iter().find(|gamepad| gamepad.id() == id)
    }

    /// The controller with this id, to change something about it.
    pub fn get_mut(&mut self, id: GamepadId) -> Option<&mut Gamepad> {
        self.iter_mut().find(|gamepad| gamepad.id() == id)
    }

    /// Sets whether presses and movements count. SDL turns them off while the
    /// program doesn't have the focus. This crate doesn't know the window, so
    /// it is up to the program. Releases always count.
    pub fn set_input_enabled(&mut self, is_enabled: bool) {
        self.accepts_input = is_enabled;
        for gamepad in self.iter_mut() {
            gamepad.set_accepts_input(is_enabled);
        }
    }

    /// Sets whether a left and a right Joy-Con are one gamepad, as they are at
    /// first. Otherwise each is a small one of its own, held sideways.
    pub fn set_joycon_pairs(&mut self, is_enabled: bool) {
        self.pairs_joycons = is_enabled;
        if is_enabled {
            // The next update does it.
            return;
        }
        let now = self.epoch.elapsed();
        let mut halves = Vec::new();
        for device in &mut self.devices {
            if let State::Open(gamepad) = &mut device.state
                && device.paths.len() > 1
            {
                gamepad.stop_rumble();
                remove(gamepad, now, &mut self.events);
                halves.append(&mut gamepad.take_halves());
            }
        }
        self.add_halves(halves);
    }

    /// Takes back Joy-Cons that were in pairs. Each is open again as soon as it
    /// sends something.
    fn add_halves(&mut self, halves: Vec<Gamepad>) {
        if halves.is_empty() {
            return;
        }
        let is_half = |path: &String| halves.iter().any(|half| half.path() == path);
        self.devices
            .retain(|device| !device.paths.iter().any(is_half));
        self.devices.extend(halves.into_iter().map(|half| Device {
            paths: vec![half.path().to_owned()],
            state: State::Waiting(Box::new(half)),
        }));
    }

    /// `HIDAPI_CreateCombinedJoyCons`.
    fn pair_joycons(&mut self, now: Duration) {
        while self.pairs_joycons {
            let find = |side| {
                self.devices.iter().position(|device| {
                    matches!(&device.state, State::Open(half) if half.joycon_side() == Some(side))
                })
            };
            let (Some(left), Some(right)) = (find(0), find(1)) else {
                return;
            };
            let mut paths = Vec::new();
            let halves = [left, right].map(|index| {
                let device = &mut self.devices[index];
                paths.append(&mut device.paths);
                match std::mem::replace(&mut device.state, State::Failed) {
                    State::Open(mut half) => {
                        half.stop_rumble();
                        remove(&mut half, now, &mut self.events);
                        self.events.forget_unseen(half.id());
                        *half
                    }
                    _ => unreachable!("both were just found"),
                }
            });
            self.devices.retain(|device| !device.paths.is_empty());
            let players: Vec<_> = self.iter().map(Gamepad::player).collect();
            self.last_id += 1;
            let id = GamepadId(self.last_id);
            let shared = gamepad::Shared {
                mappings: &self.mappings,
                rumbler: self.rumbler.clone(),
                epoch: self.epoch,
            };
            let mut gamepad = Gamepad::pair(id, halves, first_free(&players), shared);
            gamepad.set_accepts_input(self.accepts_input);
            log::info!("found the gamepad {gamepad:?}");
            self.events.push(id, now, EventKind::Added);
            let state = State::Open(Box::new(gamepad));
            self.devices.push(Device { paths, state });
        }
    }

    /// Sets whether there are events for the numbered parts of controllers
    /// too, such as [`EventKind::RawButton`]. They are off at first.
    pub fn set_raw_events(&mut self, is_enabled: bool) {
        self.events.has_raw = is_enabled;
    }

    /// Adds a mapping, which is a line of SDL's `gamecontrollerdb.txt`. It
    /// replaces one for the same controller. Returns whether it is used, which
    /// a `hint` in it can prevent.
    ///
    /// # Errors
    ///
    /// [`Error::InvalidMapping`] if the line isn't one.
    pub fn add_mapping(&mut self, mapping: &str) -> Result<bool> {
        let is_added = self.mappings.add(mapping)?;
        self.remap();
        Ok(is_added)
    }

    /// Adds all mappings for this system from the text of a file such as
    /// `gamecontrollerdb.txt` and returns how many. Bad lines are skipped.
    ///
    /// Most known controllers have mappings already. See
    /// [`Gamepad::has_mapping`] for those that don't, and [`MappingSetup`] for
    /// making one with the player.
    pub fn add_mappings(&mut self, text: &str) -> usize {
        let count = self.mappings.add_all(text, PLATFORM);
        self.remap();
        count
    }

    fn remap(&mut self) {
        let now = self.epoch.elapsed();
        for device in &mut self.devices {
            if let State::Open(gamepad) = &mut device.state
                && gamepad.remap(&self.mappings, now, &mut self.events)
            {
                self.events.push(gamepad.id(), now, EventKind::Remapped);
            }
        }
    }

    /// `HIDAPI_UpdateDeviceList`.
    fn find_devices(&mut self, now: Duration) {
        let mut found = match self.backend.enumerate() {
            Ok(found) => found,
            Err(err) => {
                log::warn!("could not look for gamepads: {err}");
                return;
            }
        };
        let is_found = |path: &str| found.iter().any(|info| info.path == path);
        let mut halves = Vec::new();
        self.devices.retain_mut(|device| {
            let is_present = device.paths.iter().all(|path| is_found(path));
            match &mut device.state {
                State::Failed => false,
                State::Waiting(_) | State::Unsupported => is_present,
                State::Open(gamepad) => {
                    if !is_present {
                        remove(gamepad, now, &mut self.events);
                        halves.append(&mut gamepad.take_halves());
                    }
                    is_present
                }
            }
        });
        halves.retain(|half| is_found(half.path()));
        self.add_halves(halves);
        // What the system reads has to wait for what the drivers here can't.
        found.sort_by_key(|info| info.source != Source::Hid);
        for info in &found {
            if ignore::is_ignored(info) {
                log::debug!("ignored {info:?}");
                continue;
            }
            // As in SDL, a driver of ours knows more than the system does. But
            // it may not be allowed to open the device.
            let is_same_model = |other: &HidInfo| {
                (other.vendor_id, other.product_id) == (info.vendor_id, info.product_id)
            };
            let is_better = |other: &HidInfo| {
                other.source == Source::Hid
                    && is_same_model(other)
                    && drivers::is_supported(other)
                    && !self.devices.iter().any(|device| {
                        device.paths.contains(&other.path)
                            && matches!(device.state, State::Unsupported | State::Failed)
                    })
            };
            if info.source != Source::Hid && found.iter().any(is_better) {
                log::debug!("left {info:?} to its own driver");
                // Which may have become able to read it only now.
                self.devices.retain_mut(|device| {
                    let is_same = device.paths.contains(&info.path);
                    if is_same && let State::Open(gamepad) = &mut device.state {
                        remove(gamepad, now, &mut self.events);
                    }
                    !is_same
                });
                continue;
            }
            let mut devices = self.devices.iter();
            if !devices.any(|device| device.paths.contains(&info.path)) {
                self.add_device(info.clone(), now);
            }
        }
    }

    fn add_device(&mut self, info: HidInfo, now: Duration) {
        if !drivers::is_supported(&info) {
            log::debug!("no driver for {info:?}");
            return;
        }
        let paths = vec![info.path.clone()];
        // As in SDL, the device gets a moment to be ready.
        if !cfg!(target_arch = "wasm32") {
            std::thread::sleep(Duration::from_millis(10));
        }
        let device = match self.backend.open(&info.path) {
            Ok(device) => device,
            Err(err) => {
                log::warn!("could not open the gamepad {info:?}: {err}");
                let state = State::Failed;
                self.devices.push(Device { paths, state });
                return;
            }
        };
        let Some(start) = drivers::start(&info, &*device) else {
            log::debug!("the driver can't read {info:?}");
            let state = State::Unsupported;
            self.devices.push(Device { paths, state });
            return;
        };
        self.last_id += 1;
        let players: Vec<_> = self.iter().map(Gamepad::player).collect();
        let shared = gamepad::Shared {
            mappings: &self.mappings,
            rumbler: self.rumbler.clone(),
            epoch: self.epoch,
        };
        let mut gamepad = Gamepad::new(
            GamepadId(self.last_id),
            info,
            device,
            start,
            first_free(&players),
            shared,
        );
        gamepad.set_accepts_input(self.accepts_input);
        let is_double = gamepad.bus() == Bus::Bluetooth
            && self
                .iter()
                .filter(|other| other.bus() == Bus::Usb)
                .flat_map(addresses)
                .any(|address| addresses(&gamepad).any(|other| other == address));
        let state = if gamepad.is_connected() && !is_double {
            log::info!("found the gamepad {gamepad:?}");
            self.events.push(gamepad.id(), now, EventKind::Added);
            State::Open(Box::new(gamepad))
        } else {
            State::Waiting(Box::new(gamepad))
        };
        self.devices.push(Device { paths, state });
    }
}

/// The first number that no player has.
fn first_free(players: &[usize]) -> usize {
    (0..)
        .find(|player| !players.contains(player))
        .unwrap_or_default()
}

/// What tells that two devices are the same controller. A pair of Joy-Cons has
/// two of them.
fn addresses(gamepad: &Gamepad) -> impl Iterator<Item = (u16, String)> {
    let serials = gamepad.serial().into_iter();
    let serials = serials.flat_map(|serials| serials.split(','));
    serials.map(|serial| (gamepad.vendor_id(), serial.to_owned()))
}

fn remove(gamepad: &mut Gamepad, now: Duration, events: &mut Events) {
    gamepad.disconnect(now, events);
    events.push(gamepad.id(), now, EventKind::Removed);
}

impl Drop for Gamepads {
    /// Stops all rumble.
    fn drop(&mut self) {
        self.iter_mut().for_each(Gamepad::close);
        self.rumbler.stop();
    }
}

#[cfg(test)]
mod tests;
