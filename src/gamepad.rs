//! One open controller, from SDL's `SDL_gamepad.c` and `SDL_joystick.c`.

use std::collections::VecDeque;
use std::fmt;
use std::io;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use crate::drivers::{Driver, Start};
use crate::hid::{Bus, HidDevice, HidInfo, Source};
use crate::joystick::{Change, Joystick};
use crate::mapping::{Binding, Input, Mapping, MappingDb, Output, is_between};
use crate::rumble::{Rules, Rumbler};
use crate::types::{Axis, Battery, Button, ButtonLabel, FaceStyle, Finger, GamepadKind, Sensor};
use crate::{Error, Event, EventKind, Guid, Instant, drivers, models, names};

mod pair;

const MAX_RUMBLE: Duration = Duration::from_millis(0xffff);

/// How long Guide stays pressed at least. Some controllers send press and
/// release at once.
const MIN_GUIDE: Duration = Duration::from_millis(250);

/// The same color is only sent again after this time.
const LIGHT_REPEAT: Duration = Duration::from_secs(5);

/// Tells controllers apart for as long as they are connected. One that comes
/// back has a new id.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct GamepadId(pub(crate) u32);

impl fmt::Display for GamepadId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(f)
    }
}

/// The strengths of two motors and how long they stay.
#[derive(Default)]
struct RumbleState {
    strengths: (u16, u16),
    ends_at: Option<Duration>,
    resend_at: Option<Duration>,
}

#[derive(Clone, Copy)]
enum Motors {
    Main,
    Triggers,
}

/// A connected controller.
pub struct Gamepad {
    id: GamepadId,
    info: HidInfo,
    name: String,
    guid: Guid,
    device: Arc<dyn HidDevice>,
    driver: Box<dyn Driver>,
    joystick: Joystick,
    mapping: Mapping,
    /// The binding that each joystick axis has been in last.
    last_axis_bindings: Vec<Option<Binding>>,
    last_hats: Vec<u8>,
    guide_pressed_at: Duration,
    is_guide_release_late: bool,
    rumbler: Rumbler,
    main_rumble: RumbleState,
    trigger_rumble: RumbleState,
    /// When the time of all events starts.
    epoch: Instant,
    /// What the driver says, which knows better than the ids.
    driver_kind: Option<GamepadKind>,
    /// The mapping that the driver has made up.
    driver_mapping: Option<String>,
    /// Counts from 0.
    player: usize,
    /// The last color that was wanted, and when.
    light: Option<([u8; 3], Duration)>,
}

/// Notices whether a device has sent something.
struct Watched<'a> {
    device: &'a dyn HidDevice,
    has_report: AtomicBool,
}

impl HidDevice for Watched<'_> {
    fn read(&self, data: &mut [u8], timeout: Duration) -> io::Result<usize> {
        let size = self.device.read(data, timeout)?;
        if size > 0 {
            self.has_report.store(true, Ordering::Relaxed);
        }
        Ok(size)
    }

    fn write(&self, data: &[u8]) -> io::Result<()> {
        self.device.write(data)
    }

    fn feature_report(&self, data: &mut [u8]) -> io::Result<usize> {
        self.device.feature_report(data)
    }

    fn send_feature_report(&self, data: &[u8]) -> io::Result<()> {
        self.device.send_feature_report(data)
    }
}

/// What all gamepads have in common.
pub(crate) struct Shared<'a> {
    pub mappings: &'a MappingDb,
    pub rumbler: Rumbler,
    pub epoch: Instant,
}

impl fmt::Debug for Gamepad {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Gamepad")
            .field("id", &self.id)
            .field("name", &self.name())
            .field("guid", &self.guid)
            .finish_non_exhaustive()
    }
}

impl Gamepad {
    pub(crate) fn new(
        id: GamepadId,
        mut info: HidInfo,
        device: Arc<dyn HidDevice>,
        mut start: Start,
        player: usize,
        shared: Shared<'_>,
    ) -> Self {
        if let Some(ids) = start.ids {
            (info.vendor_id, info.product_id) = ids;
        }
        let (vendor_id, product_id) = (info.vendor_id, info.product_id);
        let ids = (vendor_id, product_id, info.version);
        let (manufacturer, product) = (&info.manufacturer, &info.product);
        let mut name = names::device_name(vendor_id, product_id, manufacturer, product);
        let mut guid = match info.source {
            Source::Hid => Guid::new(info.bus, ids, manufacturer, product, Guid::DRIVER_HID),
            Source::XInput(subtype) => {
                Guid::new(Bus::Usb, ids, manufacturer, product, Guid::DRIVER_XINPUT)
                    .with_type(subtype)
            }
            Source::IoKit => Guid::new(Bus::Usb, ids, manufacturer, product, 0),
            Source::DirectInput => {
                // This is what SDL makes of it.
                let has_ids = vendor_id != 0 && product_id != 0;
                let bus = if has_ids { Bus::Usb } else { Bus::Bluetooth };
                Guid::new(bus, ids, manufacturer, product, 0)
            }
            Source::Evdev(bus) => Guid::new(info.bus, ids, manufacturer, product, 0).with_bus(bus),
            Source::Browser(kind) if vendor_id != 0 && product_id != 0 => {
                let guid = Guid::new(info.bus, ids, manufacturer, product, 0);
                guid.with_bus(drivers::browser::guid_bus(kind))
            }
            Source::Browser(_) => Guid::new(info.bus, (0, 0, 0), "", &name, 0).with_bus(0),
        };
        if let Some(better) = start.name
            && better != name
        {
            // With other ids, SDL makes the id anew.
            if start.ids.is_none() {
                guid = guid.with_name(better);
            }
            name = better.to_owned();
        }
        if start.guid_type != 0 {
            guid = guid.with_type(start.guid_type);
        }
        if let Some(version) = start.guid_version {
            guid = guid.with_version(version);
        }
        if let Some(serial) = start.serial {
            info.serial = serial;
        }
        if start.driver.is_connected() {
            start.driver.open(&*device, player);
        }
        let joystick = start.driver.joystick();
        let axes = joystick.axes().len();
        let mut this = Self {
            id,
            info,
            name,
            guid,
            device,
            driver: start.driver,
            last_axis_bindings: vec![None; axes],
            last_hats: vec![0; joystick.hats().len()],
            joystick,
            mapping: shared
                .mappings
                .get_for(guid, start.kind, start.mapping.as_deref()),
            driver_kind: start.kind,
            driver_mapping: start.mapping,
            player,
            light: None,
            guide_pressed_at: Duration::ZERO,
            is_guide_release_late: false,
            rumbler: shared.rumbler,
            main_rumble: Default::default(),
            trigger_rumble: Default::default(),
            epoch: shared.epoch,
        };
        this.set_trigger_rest();
        this
    }

    /// Which one of the connected controllers this is.
    pub fn id(&self) -> GamepadId {
        self.id
    }

    /// The controller's name.
    pub fn name(&self) -> &str {
        match self.mapping.name.as_str() {
            "*" | "" => &self.name,
            name => name,
        }
    }

    /// The family of the controller.
    pub fn kind(&self) -> GamepadKind {
        if let Some(kind) = self.mapping.kind {
            return kind;
        }
        if let Some(kind) = self.driver_kind {
            return kind;
        }
        let known = models::find(self.info.vendor_id, self.info.product_id);
        match known.map(|(kind, _)| kind) {
            Some(kind) if kind != GamepadKind::Standard => kind,
            // Most likely it is one of these.
            _ if self.guid.is_xinput() => GamepadKind::XboxOne,
            _ => GamepadKind::Standard,
        }
    }

    /// The id of the model in SDL's mappings.
    pub fn guid(&self) -> Guid {
        self.guid
    }

    /// The USB vendor id.
    pub fn vendor_id(&self) -> u16 {
        self.info.vendor_id
    }

    /// The USB product id.
    pub fn product_id(&self) -> u16 {
        self.info.product_id
    }

    /// The release number of the product.
    pub fn product_version(&self) -> u16 {
        self.info.version
    }

    /// The serial number, if the controller tells it.
    pub fn serial(&self) -> Option<&str> {
        Some(self.info.serial.as_str()).filter(|serial| !serial.is_empty())
    }

    /// Where the system has the controller.
    pub fn path(&self) -> &str {
        &self.info.path
    }

    /// How the controller is connected.
    pub fn bus(&self) -> Bus {
        self.info.bus
    }

    /// The state of the battery, if the controller tells it.
    pub fn battery(&self) -> Option<Battery> {
        self.joystick.battery()
    }

    /// The controller without a mapping, with numbers for all parts.
    pub fn joystick(&self) -> &Joystick {
        &self.joystick
    }

    /// The mapping in use, as a line of SDL's `gamecontrollerdb.txt`.
    pub fn mapping(&self) -> String {
        let Mapping { name, fields, .. } = &self.mapping;
        let mut line = format!("{},{name},{fields}", self.guid);
        if !line.ends_with(',') {
            line.push(',');
        }
        if !line.contains(",platform:") {
            line += &format!("platform:{},", crate::PLATFORM);
        }
        line
    }

    /// Whether it is known what the parts of the controller are. If not, it has
    /// no buttons and no axes here, only in [`Gamepad::joystick`], until
    /// [`Gamepads::add_mapping`](crate::Gamepads::add_mapping) tells. That is so
    /// for rare controllers, and for joysticks and wheels.
    pub fn has_mapping(&self) -> bool {
        !self.mapping.bindings.is_empty()
    }

    /// Whether the mapping is only SDL's guess, because neither SDL nor the
    /// browser knows this controller. It is often wrong then, and the program
    /// should offer a [`MappingSetup`](crate::MappingSetup). This is never so
    /// outside of browsers, and no longer so with a mapping from
    /// [`Gamepads::add_mapping`](crate::Gamepads::add_mapping).
    pub fn is_mapping_a_guess(&self) -> bool {
        self.mapping.is_fallback && self.driver.guesses_mapping()
    }

    /// The time since the start, as events have it.
    pub(crate) fn now(&self) -> Duration {
        self.epoch.elapsed()
    }

    /// Whether the controller has this button.
    pub fn has_button(&self, button: Button) -> bool {
        let mut bindings = self.mapping.bindings.iter();
        bindings.any(|binding| binding.output == Output::Button(button))
    }

    /// Whether the button is pressed. `false` if there is no such button.
    pub fn is_pressed(&self, button: Button) -> bool {
        let bindings = self.mapping.bindings.iter();
        let mut bindings = bindings.filter(|b| b.output == Output::Button(button));
        bindings.any(|binding| match binding.input {
            Input::Axis { axis, min, max } => self.joystick_axis(axis).is_some_and(|value| {
                is_between(value, min, max) && Binding::is_pressed(value, min, max)
            }),
            _ => self.is_input_pressed(binding.input),
        })
    }

    /// Whether the controller has this axis.
    pub fn has_axis(&self, axis: Axis) -> bool {
        let mut bindings = self.mapping.bindings.iter();
        bindings.any(|binding| matches!(binding.output, Output::Axis { axis: a, .. } if a == axis))
    }

    /// The position of a stick or trigger, 0 if there is none. See [`Axis`]
    /// for the range. This has no dead zone.
    pub fn axis(&self, axis: Axis) -> i16 {
        for binding in &self.mapping.bindings {
            let Output::Axis { axis: a, min, max } = binding.output else {
                continue;
            };
            if a != axis {
                continue;
            }
            let value = match binding.input {
                Input::Axis {
                    axis,
                    min: from_min,
                    max: from_max,
                } => match self.joystick_axis(axis) {
                    Some(value) if is_between(value, from_min, from_max) => {
                        Binding::scale(value, (from_min, from_max), (min, max))
                    }
                    _ => 0,
                },
                input if self.is_input_pressed(input) => max,
                _ => 0,
            };
            // Another binding can have the other half of the axis.
            if value != 0 && is_between(value, min, max) {
                return clamp(value);
            }
        }
        0
    }

    /// [`Gamepad::axis`] from -1 to 1, or from 0 to 1 for triggers.
    pub fn axis_f32(&self, axis: Axis) -> f32 {
        (f32::from(self.axis(axis)) / f32::from(i16::MAX)).max(-1.0)
    }

    fn joystick_axis(&self, axis: usize) -> Option<i32> {
        self.joystick.axes().nth(axis).map(i32::from)
    }

    /// Whether a button or a hat's direction is pressed.
    fn is_input_pressed(&self, input: Input) -> bool {
        match input {
            Input::Axis { .. } => false,
            Input::Button(button) => self.joystick.buttons().get(button) == Some(&true),
            Input::Hat { hat, mask } => {
                let hat = self.joystick.hats().get(hat);
                hat.is_some_and(|value| value & mask != 0)
            }
        }
    }

    /// What is printed on one of the four main buttons. `None` for others.
    pub fn label(&self, button: Button) -> Option<ButtonLabel> {
        let style = self.mapping.face_style;
        style
            .unwrap_or_else(|| FaceStyle::of_kind(self.kind()))
            .label(button)
    }

    /// Whether the controller has this sensor.
    pub fn has_sensor(&self, sensor: Sensor) -> bool {
        self.sensor_rate(sensor).is_some()
    }

    /// How many values a sensor sends in a second, if there is one.
    pub fn sensor_rate(&self, sensor: Sensor) -> Option<f32> {
        self.joystick.sensor_rate(sensor)
    }

    /// Turns a sensor on or off. They are off at first, because they make many
    /// events.
    ///
    /// # Errors
    ///
    /// [`Error::Unsupported`] if the controller lacks it, or [`Error::Io`] if
    /// it doesn't answer.
    pub fn set_sensor_enabled(&mut self, sensor: Sensor, is_enabled: bool) -> Result<(), Error> {
        let was_enabled = self.sensor(sensor).is_some();
        let had_enabled = self.joystick.has_enabled_sensor();
        if !self.joystick.enable_sensor(sensor, is_enabled) {
            return Err(Error::Unsupported);
        }
        let has_enabled = self.joystick.has_enabled_sensor();
        if has_enabled != had_enabled
            && let Err(err) = self.driver.set_sensors_enabled(&*self.device, has_enabled)
        {
            self.joystick.enable_sensor(sensor, was_enabled);
            return Err(err.into());
        }
        Ok(())
    }

    /// The last value of a sensor, `None` if it is off or there is none. See
    /// [`Sensor`] for what the values mean.
    pub fn sensor(&self, sensor: Sensor) -> Option<[f32; 3]> {
        self.joystick.sensor_data(sensor)
    }

    /// How many touchpads the controller has.
    pub fn touchpad_count(&self) -> usize {
        self.joystick.touchpads().len()
    }

    /// The fingers that a touchpad knows, those that don't touch it too. Empty
    /// if there is no such touchpad. If there are two, 0 is the left one.
    pub fn fingers(&self, touchpad: usize) -> &[Finger] {
        let touchpad = self.joystick.touchpads().get(touchpad);
        touchpad.map_or(&[], Vec::as_slice)
    }

    /// The player's number, which counts from 0. At first it is the first one
    /// that no other controller has.
    pub fn player(&self) -> usize {
        self.player
    }

    /// Sets the player's number, which controllers with lights for it show.
    /// Several can have the same.
    pub fn set_player(&mut self, player: usize) {
        self.player = player;
        self.driver.set_player(&*self.device, player);
        self.send_reports();
    }

    /// Whether [`Gamepad::set_light`] works.
    pub fn can_set_light(&self) -> bool {
        self.driver.can_set_light()
    }

    /// Sets the color of the controller's light, such as the bar of a
    /// PlayStation controller. The light around Home on a Nintendo Switch
    /// controller has only a brightness, which is the greatest of the three.
    ///
    /// # Errors
    ///
    /// [`Error::Unsupported`] if the controller has no such light, or
    /// [`Error::Io`] if it doesn't answer.
    pub fn set_light(&mut self, red: u8, green: u8, blue: u8) -> Result<(), Error> {
        self.set_light_at([red, green, blue], self.epoch.elapsed())
    }

    pub(crate) fn set_light_at(&mut self, color: [u8; 3], now: Duration) -> Result<(), Error> {
        if !self.can_set_light() {
            return Err(Error::Unsupported);
        }
        let is_old = self
            .light
            .is_some_and(|(last, at)| last == color && now < at + LIGHT_REPEAT);
        if is_old {
            return Ok(());
        }
        self.light = Some((color, now));
        let result = self.driver.set_light(&*self.device, color);
        self.send_reports();
        Ok(result?)
    }

    /// Sends the controller a report that only its kind understands, such as
    /// the state of a DualSense's triggers. The bytes are the same as for
    /// `SDL_SendGamepadEffect`.
    ///
    /// # Errors
    ///
    /// [`Error::Unsupported`] if there are none for this kind or the length is
    /// wrong, or [`Error::Io`] if the controller doesn't answer.
    pub fn send_effect(&mut self, data: &[u8]) -> Result<(), Error> {
        if data.is_empty() {
            return Err(Error::Unsupported);
        }
        let result = self.driver.send_effect(&*self.device, data);
        self.send_reports();
        result.map_err(|err| match err.kind() {
            io::ErrorKind::Unsupported => Error::Unsupported,
            _ => err.into(),
        })
    }

    /// Whether [`Gamepad::rumble`] works.
    pub fn can_rumble(&self) -> bool {
        self.driver.can_rumble()
    }

    /// Whether [`Gamepad::rumble_triggers`] works.
    pub fn can_rumble_triggers(&self) -> bool {
        self.driver.can_rumble_triggers()
    }

    /// Shakes the controller, or stops it with two zeros.
    ///
    /// `low_frequency` is the strength of the large motor on the left and
    /// `high_frequency` of the small one on the right. The rumble ends after
    /// `duration`, at most 65.5 seconds. With `None` it stays until the next
    /// call.
    ///
    /// Both need [`Gamepads::update`](crate::Gamepads::update) to be called
    /// meanwhile.
    ///
    /// # Errors
    ///
    /// [`Error::Unsupported`] if the controller can't.
    pub fn rumble(
        &mut self,
        low_frequency: u16,
        high_frequency: u16,
        duration: impl Into<Option<Duration>>,
    ) -> Result<(), Error> {
        let strengths = (low_frequency, high_frequency);
        self.start_rumble(
            Motors::Main,
            strengths,
            duration.into(),
            self.epoch.elapsed(),
        )
    }

    /// Shakes the triggers, as [`Gamepad::rumble`] does with the controller.
    ///
    /// # Errors
    ///
    /// [`Error::Unsupported`] if the controller can't. Few can.
    pub fn rumble_triggers(
        &mut self,
        left: u16,
        right: u16,
        duration: impl Into<Option<Duration>>,
    ) -> Result<(), Error> {
        let now = self.epoch.elapsed();
        self.start_rumble(Motors::Triggers, (left, right), duration.into(), now)
    }

    fn rumble_state(&mut self, motors: Motors) -> &mut RumbleState {
        match motors {
            Motors::Main => &mut self.main_rumble,
            Motors::Triggers => &mut self.trigger_rumble,
        }
    }

    fn send_rumble(&mut self, motors: Motors, (a, b): (u16, u16)) -> Result<(), Error> {
        let report = match motors {
            Motors::Main => self.driver.rumble(a, b),
            Motors::Triggers => self.driver.rumble_triggers(a, b),
        };
        let report = report.ok_or(Error::Unsupported)?;
        self.send_reports();
        if !report.is_empty() {
            self.send_report(report);
        }
        Ok(())
    }

    /// Sends what the driver has waiting.
    fn send_reports(&mut self) {
        for report in self.driver.take_reports() {
            self.send_report(report);
        }
    }

    fn send_report(&self, report: Vec<u8>) {
        let rules = Rules {
            header: self.driver.report_header_length(),
            interval: self.driver.rumble_interval(),
            is_feature: self.driver.rumbles_with_features(),
        };
        self.rumbler.send(&self.device, report, rules);
    }

    /// `SDL_RumbleJoystick`.
    fn start_rumble(
        &mut self,
        motors: Motors,
        strengths: (u16, u16),
        duration: Option<Duration>,
        now: Duration,
    ) -> Result<(), Error> {
        let can_rumble = match motors {
            Motors::Main => self.can_rumble(),
            Motors::Triggers => self.can_rumble_triggers(),
        };
        if !can_rumble {
            return Err(Error::Unsupported);
        }
        if strengths != self.rumble_state(motors).strengths {
            self.send_rumble(motors, strengths)?;
            let resend_at = now + self.driver.rumble_resend();
            self.rumble_state(motors).resend_at = Some(resend_at);
        }
        let state = self.rumble_state(motors);
        state.strengths = strengths;
        if strengths == (0, 0) {
            state.ends_at = None;
            state.resend_at = None;
        } else {
            state.ends_at = duration.map(|duration| now + duration.min(MAX_RUMBLE));
        }
        Ok(())
    }

    fn update_rumble(&mut self, motors: Motors, now: Duration) {
        let resend_at = now + self.driver.rumble_resend();
        let state = self.rumble_state(motors);
        let strengths = state.strengths;
        let result = if state.ends_at.is_some_and(|time| now >= time) {
            self.start_rumble(motors, (0, 0), None, now)
        } else if state.resend_at.is_some_and(|time| now >= time) {
            state.resend_at = Some(resend_at);
            self.send_rumble(motors, strengths)
        } else {
            return;
        };
        if let Err(err) = result {
            log::debug!("could not update rumble: {err}");
        }
    }

    pub(crate) fn stop_rumble(&mut self) {
        for motors in [Motors::Main, Motors::Triggers] {
            if self.rumble_state(motors).strengths != (0, 0) {
                let _ = self.start_rumble(motors, (0, 0), None, Duration::ZERO);
            }
        }
    }

    pub(crate) fn set_accepts_input(&mut self, accepts_input: bool) {
        self.joystick.accepts_input = accepts_input;
    }

    /// Reads the controller. An error means that it is gone.
    pub(crate) fn update(&mut self, now: Duration, events: &mut Events) -> io::Result<()> {
        let result = self.driver.update(&*self.device, &mut self.joystick, now);
        self.send_reports();
        self.handle_changes(now, events);
        result?;
        if self.is_guide_release_late && now >= self.guide_pressed_at + MIN_GUIDE {
            self.release_guide(now, events);
        }
        self.update_rumble(Motors::Main, now);
        self.update_rumble(Motors::Triggers, now);
        Ok(())
    }

    /// Whether there is a controller, and not only its dongle.
    pub(crate) fn is_connected(&self) -> bool {
        self.driver.is_connected()
    }

    /// Reads a dongle that has no controller, or a controller that another
    /// connection is used for. Returns whether there was something to read.
    pub(crate) fn wait(&mut self, now: Duration) -> io::Result<bool> {
        let device = Watched {
            device: &*self.device,
            has_report: AtomicBool::new(false),
        };
        let result = self.driver.update(&device, &mut self.joystick, now);
        let has_report = device.has_report.into_inner();
        self.joystick.take_changes();
        self.send_reports();
        result.map(|()| has_report)
    }

    /// Stops everything that this has started.
    pub(crate) fn close(&mut self) {
        self.stop_rumble();
        self.driver.close(&*self.device);
    }

    /// Starts anew, for another controller at the same dongle.
    pub(crate) fn renew(
        &mut self,
        id: GamepadId,
        player: usize,
        mappings: &MappingDb,
        accepts_input: bool,
    ) {
        self.id = id;
        self.player = player;
        self.driver.open(&*self.device, player);
        self.joystick = self.driver.joystick();
        self.joystick.accepts_input = accepts_input;
        self.mapping =
            mappings.get_for(self.guid, self.driver_kind, self.driver_mapping.as_deref());
        self.last_axis_bindings.fill(None);
        self.last_hats.fill(0);
        self.is_guide_release_late = false;
        self.main_rumble = Default::default();
        self.trigger_rumble = Default::default();
        self.light = None;
        self.set_trigger_rest();
    }

    /// Lets go of everything, for a controller that is gone.
    pub(crate) fn disconnect(&mut self, now: Duration, events: &mut Events) {
        self.joystick.recenter();
        self.handle_changes(now, events);
        if self.is_guide_release_late {
            self.release_guide(now, events);
        }
    }

    /// Takes the mapping from `mappings`. Returns whether it is another one.
    pub(crate) fn remap(
        &mut self,
        mappings: &MappingDb,
        now: Duration,
        events: &mut Events,
    ) -> bool {
        let mapping = mappings.get_for(self.guid, self.driver_kind, self.driver_mapping.as_deref());
        if mapping == self.mapping {
            return false;
        }
        // Nothing may stay pressed that the new mapping has elsewhere.
        self.disconnect(now, events);
        self.mapping = mapping;
        self.last_axis_bindings.fill(None);
        self.set_trigger_rest();
        true
    }

    fn set_trigger_rest(&mut self) {
        for binding in &self.mapping.bindings {
            if let Binding {
                input: Input::Axis { axis, min, .. },
                output: Output::Axis { axis: output, .. },
            } = binding
                && output.is_trigger()
            {
                self.joystick.set_axis_rest(*axis, clamp(*min));
            }
        }
    }

    fn handle_changes(&mut self, now: Duration, events: &mut Events) {
        for change in self.joystick.take_changes() {
            let raw = match change {
                Change::Axis { axis, value } => EventKind::RawAxis { axis, value },
                Change::Button { button, is_down } => EventKind::RawButton {
                    button,
                    pressed: is_down,
                },
                Change::Hat { hat, value } => EventKind::RawHat { hat, value },
                Change::Sensor {
                    sensor,
                    data,
                    sensor_time,
                } => {
                    let kind = EventKind::Sensor {
                        sensor,
                        data,
                        sensor_time,
                    };
                    events.push(self.id, now, kind);
                    continue;
                }
                Change::Touch {
                    touchpad,
                    finger,
                    state,
                } => {
                    let kind = EventKind::Touch {
                        touchpad,
                        finger,
                        state,
                    };
                    events.push(self.id, now, kind);
                    continue;
                }
                Change::Battery(battery) => {
                    events.push(self.id, now, EventKind::Battery(battery));
                    continue;
                }
            };
            if events.has_raw {
                events.push(self.id, now, raw);
            }
            match change {
                Change::Axis { axis, value } => self.handle_axis(axis, value, now, events),
                Change::Button { button, is_down } => {
                    self.handle_button(button, is_down, now, events);
                }
                Change::Hat { hat, value } => self.handle_hat(hat, value, now, events),
                Change::Sensor { .. } | Change::Touch { .. } | Change::Battery(_) => {}
            }
        }
    }

    /// `HandleJoystickAxis`.
    fn handle_axis(&mut self, axis: usize, value: i16, now: Duration, events: &mut Events) {
        let value = i32::from(value);
        let mut bindings = self.mapping.bindings.iter().copied();
        let binding = bindings.find(|binding| {
            matches!(binding.input, Input::Axis { axis: a, min, max }
                if a == axis && is_between(value, min, max))
        });
        let Some(last) = self.last_axis_bindings.get_mut(axis) else {
            return;
        };
        if let Some(last) = std::mem::replace(last, binding)
            && !binding.is_some_and(|binding| binding.output.is_same_part(&last.output))
        {
            self.reset(last.output, now, events);
        }
        let Some(Binding {
            input: Input::Axis { min, max, .. },
            output,
        }) = binding
        else {
            return;
        };
        match output {
            Output::Axis {
                axis,
                min: to_min,
                max: to_max,
            } => {
                let value = Binding::scale(value, (min, max), (to_min, to_max));
                self.send_axis(axis, value, now, events);
            }
            Output::Button(button) => {
                self.send_button(button, Binding::is_pressed(value, min, max), now, events);
            }
        }
    }

    /// `HandleJoystickButton`.
    fn handle_button(&mut self, button: usize, is_down: bool, now: Duration, events: &mut Events) {
        let mut bindings = self.mapping.bindings.iter();
        let binding = bindings.find(|binding| binding.input == Input::Button(button));
        match binding.map(|binding| binding.output) {
            Some(Output::Axis { axis, min, max }) => {
                self.send_axis(axis, if is_down { max } else { min }, now, events);
            }
            Some(Output::Button(button)) => self.send_button(button, is_down, now, events),
            None => {}
        }
    }

    /// `HandleJoystickHat`.
    fn handle_hat(&mut self, hat: usize, value: u8, now: Duration, events: &mut Events) {
        let Some(last) = self.last_hats.get_mut(hat) else {
            return;
        };
        let changed = std::mem::replace(last, value) ^ value;
        for index in 0..self.mapping.bindings.len() {
            let Binding { input, output } = self.mapping.bindings[index];
            let Input::Hat { hat: h, mask } = input else {
                continue;
            };
            if h != hat || changed & mask == 0 {
                continue;
            }
            match output {
                _ if value & mask == 0 => self.reset(output, now, events),
                Output::Axis { axis, max, .. } => self.send_axis(axis, max, now, events),
                Output::Button(button) => self.send_button(button, true, now, events),
            }
        }
    }

    fn reset(&mut self, output: Output, now: Duration, events: &mut Events) {
        match output {
            Output::Axis { axis, .. } => self.send_axis(axis, 0, now, events),
            Output::Button(button) => self.send_button(button, false, now, events),
        }
    }

    fn send_axis(&mut self, axis: Axis, value: i32, now: Duration, events: &mut Events) {
        let value = clamp(value);
        events.push(self.id, now, EventKind::Axis { axis, value });
    }

    fn send_button(&mut self, button: Button, pressed: bool, now: Duration, events: &mut Events) {
        if button == Button::Guide {
            if pressed {
                self.guide_pressed_at = now;
                if self.is_guide_release_late {
                    // It counts as still pressed.
                    return;
                }
            } else {
                if now < self.guide_pressed_at + MIN_GUIDE {
                    self.is_guide_release_late = true;
                    return;
                }
                self.is_guide_release_late = false;
            }
        }
        events.push(self.id, now, EventKind::Button { button, pressed });
    }

    fn release_guide(&mut self, now: Duration, events: &mut Events) {
        self.is_guide_release_late = false;
        let kind = EventKind::Button {
            button: Button::Guide,
            pressed: false,
        };
        events.push(self.id, now, kind);
    }
}

fn clamp(value: i32) -> i16 {
    value.clamp(i16::MIN.into(), i16::MAX.into()) as i16
}

/// The events that the program has not read yet.
#[derive(Debug, Default)]
pub(crate) struct Events {
    pub queue: VecDeque<Event>,
    /// Whether to have events for the joystick's parts too.
    pub has_raw: bool,
}

impl Events {
    /// Drops everything about a controller whose [`EventKind::Added`] nobody
    /// has read yet.
    pub(crate) fn forget_unseen(&mut self, id: GamepadId) {
        let mut events = self.queue.iter();
        if events.any(|event| event.gamepad == id && event.kind == EventKind::Added) {
            self.queue.retain(|event| event.gamepad != id);
        }
    }

    pub fn push(&mut self, gamepad: GamepadId, time: Duration, kind: EventKind) {
        self.queue.push_back(Event {
            gamepad,
            time,
            kind,
        });
    }
}
