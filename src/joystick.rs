//! The raw state of a controller, before a mapping gives its parts a meaning.
//! From SDL's `SDL_joystick.c`.

use std::time::Duration;

use crate::types::{Battery, Sensor};

/// The directions of a hat, which is what a directional pad is to HID. Several
/// can be set at once.
pub mod hat {
    /// Nothing is pressed.
    pub const CENTERED: u8 = 0;
    /// Up.
    pub const UP: u8 = 1;
    /// Right.
    pub const RIGHT: u8 = 2;
    /// Down.
    pub const DOWN: u8 = 4;
    /// Left.
    pub const LEFT: u8 = 8;
}

#[derive(Clone, Copy, Debug, Default)]
struct AxisState {
    value: i16,
    /// The value at rest.
    zero: i16,
    initial_value: i16,
    has_initial_value: bool,
    has_second_value: bool,
    has_sent_initial_value: bool,
}

#[derive(Clone, Copy, Debug)]
struct SensorState {
    kind: Sensor,
    rate: f32,
    is_enabled: bool,
    data: [f32; 3],
}

/// Something about a [`Joystick`] that has changed.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum Change {
    Axis {
        axis: usize,
        value: i16,
    },
    Button {
        button: usize,
        is_down: bool,
    },
    Hat {
        hat: usize,
        value: u8,
    },
    Sensor {
        sensor: Sensor,
        data: [f32; 3],
        sensor_time: Duration,
    },
    Battery(Battery),
}

/// A controller as its driver sees it, with numbered axes, buttons and hats.
///
/// [`Gamepad`](crate::Gamepad) has the same with names, which is what most
/// games want. This is for showing or making mappings.
#[derive(Debug, Default)]
pub struct Joystick {
    axes: Vec<AxisState>,
    buttons: Vec<bool>,
    hats: Vec<u8>,
    sensors: Vec<SensorState>,
    battery: Option<Battery>,
    /// Whether presses count. If not, only releases do.
    pub(crate) accepts_input: bool,
    changes: Vec<Change>,
}

impl Joystick {
    /// The values of all axes, from -32768 to 32767. Triggers are at -32768 at
    /// rest.
    pub fn axes(&self) -> impl ExactSizeIterator<Item = i16> + '_ {
        self.axes.iter().map(|axis| axis.value)
    }

    /// Whether each of the buttons is pressed.
    pub fn buttons(&self) -> &[bool] {
        &self.buttons
    }

    /// The directions of all hats, see [`hat`].
    pub fn hats(&self) -> &[u8] {
        &self.hats
    }

    pub(crate) fn battery(&self) -> Option<Battery> {
        self.battery
    }

    /// Makes a joystick with the six axes of a gamepad at rest, the triggers
    /// at the end, and one hat.
    pub(crate) fn new_gamepad(buttons: usize) -> Self {
        Self::with_rest([0, 0, 0, 0, i16::MIN, i16::MIN], buttons)
    }

    /// Makes a joystick whose axes have these values at rest, with one hat.
    pub(crate) fn with_rest(axes: [i16; 6], buttons: usize) -> Self {
        let axis = |rest| AxisState {
            value: rest,
            zero: rest,
            initial_value: rest,
            has_initial_value: true,
            ..Default::default()
        };
        Self {
            axes: axes.map(axis).to_vec(),
            buttons: vec![false; buttons],
            hats: vec![hat::CENTERED],
            accepts_input: true,
            ..Default::default()
        }
    }

    /// Adds axes that are at the least value at rest, as triggers are.
    pub(crate) fn add_axes_at_min(&mut self, count: usize) {
        let mut others = Self::with_rest([i16::MIN; 6], 0).axes;
        others.truncate(1);
        self.axes.extend(others.repeat(count));
    }

    /// Makes a joystick with any number of parts. The first value of an axis is
    /// taken for the one at rest.
    pub(crate) fn new_generic(axes: usize, buttons: usize, hats: usize) -> Self {
        Self {
            axes: vec![AxisState::default(); axes],
            buttons: vec![false; buttons],
            hats: vec![hat::CENTERED; hats],
            accepts_input: true,
            ..Default::default()
        }
    }

    pub(crate) fn add_sensor(&mut self, kind: Sensor, rate: f32) {
        self.sensors.push(SensorState {
            kind,
            rate,
            is_enabled: false,
            data: [0.0; 3],
        });
    }

    pub(crate) fn add_sensors_of(&mut self, other: &Self) {
        for sensor in &other.sensors {
            self.add_sensor(sensor.kind, sensor.rate);
        }
    }

    fn find_sensor(&self, kind: Sensor) -> Option<&SensorState> {
        self.sensors.iter().find(|sensor| sensor.kind == kind)
    }

    pub(crate) fn sensor_rate(&self, kind: Sensor) -> Option<f32> {
        self.find_sensor(kind).map(|sensor| sensor.rate)
    }

    pub(crate) fn sensor_data(&self, kind: Sensor) -> Option<[f32; 3]> {
        self.find_sensor(kind)
            .filter(|sensor| sensor.is_enabled)
            .map(|sensor| sensor.data)
    }

    /// Returns whether there is such a sensor.
    pub(crate) fn enable_sensor(&mut self, kind: Sensor, is_enabled: bool) -> bool {
        let sensor = self.sensors.iter_mut().find(|sensor| sensor.kind == kind);
        sensor
            .map(|sensor| sensor.is_enabled = is_enabled)
            .is_some()
    }

    pub(crate) fn has_enabled_sensor(&self) -> bool {
        self.sensors.iter().any(|sensor| sensor.is_enabled)
    }

    pub(crate) fn take_changes(&mut self) -> Vec<Change> {
        std::mem::take(&mut self.changes)
    }

    /// Tells what value an axis has at rest.
    pub(crate) fn set_axis_rest(&mut self, axis: usize, rest: i16) {
        if let Some(axis) = self.axes.get_mut(axis) {
            axis.value = rest;
            axis.zero = rest;
        }
    }

    /// `SDL_SendJoystickAxis`.
    pub(crate) fn send_axis(&mut self, axis: usize, value: i16) {
        const MAX: i32 = i16::MAX as i32;
        /// Smaller changes at the start are no sign that somebody uses the axis.
        const MAX_JITTER: i32 = MAX / 80;

        let Some(state) = self.axes.get_mut(axis) else {
            return;
        };
        let distance = i32::from(value).abs();
        let is_first_value_odd = !state.has_second_value
            && (state.initial_value <= -32767 || state.initial_value == i16::MAX)
            && distance < MAX / 4;
        if !state.has_initial_value || is_first_value_odd {
            state.initial_value = value;
            state.value = value;
            state.zero = value;
            state.has_initial_value = true;
        } else if value == state.value {
            return;
        } else {
            state.has_second_value = true;
        }
        if !state.has_sent_initial_value {
            if (i32::from(value) - i32::from(state.value)).abs() <= MAX_JITTER {
                return;
            }
            state.has_sent_initial_value = true;
            let value = state.initial_value;
            if self.accepts_input {
                state.value = value;
                self.changes.push(Change::Axis { axis, value });
            }
        }
        let is_moving_away = (value > state.zero && value >= state.value)
            || (value < state.zero && value <= state.value);
        if !self.accepts_input && is_moving_away {
            return;
        }
        state.value = value;
        self.changes.push(Change::Axis { axis, value });
    }

    /// `SDL_SendJoystickButton`.
    pub(crate) fn send_button(&mut self, button: usize, is_down: bool) {
        let Some(state) = self.buttons.get_mut(button) else {
            return;
        };
        if *state == is_down || (is_down && !self.accepts_input) {
            return;
        }
        *state = is_down;
        self.changes.push(Change::Button { button, is_down });
    }

    /// `SDL_SendJoystickHat`.
    pub(crate) fn send_hat(&mut self, hat: usize, value: u8) {
        let Some(state) = self.hats.get_mut(hat) else {
            return;
        };
        if *state == value || (value != hat::CENTERED && !self.accepts_input) {
            return;
        }
        *state = value;
        self.changes.push(Change::Hat { hat, value });
    }

    /// `SDL_SendJoystickSensor`. `sensor_time` is the controller's own clock.
    pub(crate) fn send_sensor(&mut self, kind: Sensor, sensor_time: Duration, data: [f32; 3]) {
        if !self.accepts_input {
            return;
        }
        let sensor = self.sensors.iter_mut().find(|sensor| sensor.kind == kind);
        if let Some(sensor) = sensor.filter(|sensor| sensor.is_enabled) {
            sensor.data = data;
            self.changes.push(Change::Sensor {
                sensor: kind,
                data,
                sensor_time,
            });
        }
    }

    /// `SDL_SendJoystickPowerInfo`.
    pub(crate) fn send_battery(&mut self, battery: Battery) {
        if self.battery != Some(battery) {
            self.battery = Some(battery);
            self.changes.push(Change::Battery(battery));
        }
    }

    /// Lets go of everything, `SDL_PrivateJoystickForceRecentering`.
    pub(crate) fn recenter(&mut self) {
        for axis in 0..self.axes.len() {
            self.send_axis(axis, self.axes[axis].zero);
        }
        for button in 0..self.buttons.len() {
            self.send_button(button, false);
        }
        for hat in 0..self.hats.len() {
            self.send_hat(hat, hat::CENTERED);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn small_movement_at_the_start_is_noise() {
        let mut joystick = Joystick::new_gamepad(1);
        joystick.send_axis(0, 300);
        assert_eq!(joystick.take_changes(), []);
        joystick.send_axis(0, 1000);
        let axis = |value| Change::Axis { axis: 0, value };
        assert_eq!(joystick.take_changes(), [axis(0), axis(1000)]);
        // From then on every change counts.
        joystick.send_axis(0, 1001);
        assert_eq!(joystick.take_changes(), [axis(1001)]);
        joystick.send_axis(0, 1001);
        assert_eq!(joystick.take_changes(), []);
    }

    #[test]
    fn without_focus_only_releases_count() {
        let mut joystick = Joystick::new_gamepad(2);
        joystick.send_button(0, true);
        joystick.send_axis(0, 20000);
        joystick.take_changes();
        joystick.accepts_input = false;
        joystick.send_button(1, true);
        joystick.send_hat(0, hat::UP);
        joystick.send_axis(0, 30000);
        joystick.send_axis(1, 30000);
        assert_eq!(joystick.take_changes(), []);
        joystick.send_button(0, false);
        joystick.send_axis(0, 0);
        assert_eq!(
            joystick.take_changes(),
            [
                Change::Button {
                    button: 0,
                    is_down: false
                },
                Change::Axis { axis: 0, value: 0 }
            ]
        );
    }

    #[test]
    fn parts_that_do_not_exist_are_ignored() {
        let mut joystick = Joystick::new_gamepad(1);
        joystick.send_button(9, true);
        joystick.send_axis(9, 9);
        joystick.send_hat(9, 1);
        joystick.send_sensor(Sensor::Gyroscope, Duration::ZERO, [1.0; 3]);
        assert_eq!(joystick.take_changes(), []);
    }
}
