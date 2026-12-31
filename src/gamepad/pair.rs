//! Two Joy-Cons as one gamepad, SDL's `SDL_hidapi_combined.c` and
//! `HIDAPI_CreateCombinedJoyCons`.

use super::*;
use crate::hid::HidDevice;
use crate::ids::*;

/// Stands for the devices of both halves, which have their own.
struct NoDevice;

impl HidDevice for NoDevice {
    fn read(&self, _data: &mut [u8], _timeout: Duration) -> io::Result<usize> {
        Ok(0)
    }

    fn write(&self, _data: &[u8]) -> io::Result<()> {
        Ok(())
    }

    fn feature_report(&self, _data: &mut [u8]) -> io::Result<usize> {
        Err(io::ErrorKind::Unsupported.into())
    }
}

/// The left half and the right one. It is empty once they are apart again.
struct Pair(Vec<Gamepad>);

impl Pair {
    /// Does something with both. It has worked if it has with one of them.
    fn with_both(
        &mut self,
        mut action: impl FnMut(&mut dyn Driver, &dyn HidDevice) -> io::Result<()>,
    ) -> io::Result<()> {
        let mut result = Ok(());
        let mut has_worked = false;
        for half in &mut self.0 {
            match action(&mut *half.driver, &*half.device) {
                Ok(()) => has_worked = true,
                Err(err) => result = Err(err),
            }
        }
        if has_worked { Ok(()) } else { result }
    }
}

impl Driver for Pair {
    fn joystick(&self) -> Joystick {
        let mut halves = self.0.iter().map(|half| half.driver.joystick());
        let mut joystick = halves.next().unwrap_or_default();
        for half in halves {
            joystick.add_sensors_of(&half);
        }
        joystick
    }

    fn is_connected(&self) -> bool {
        !self.0.is_empty() && self.0.iter().all(Gamepad::is_connected)
    }

    /// They are open already, so this only has to change their roles.
    fn open(&mut self, _device: &dyn HidDevice, player: usize) {
        for half in &mut self.0 {
            half.stop_rumble();
            if half.joystick.has_enabled_sensor()
                && let Err(err) = half.driver.set_sensors_enabled(&*half.device, false)
            {
                log::debug!("could not turn off the sensors of a Joy-Con: {err}");
            }
            half.driver.set_paired(true);
            half.driver.set_player(&*half.device, player);
        }
    }

    fn close(&mut self, _device: &dyn HidDevice) {
        for half in &mut self.0 {
            half.driver.close(&*half.device);
        }
    }

    fn update(
        &mut self,
        _device: &dyn HidDevice,
        joystick: &mut Joystick,
        now: Duration,
    ) -> io::Result<()> {
        for half in &mut self.0 {
            let result = half.driver.update(&*half.device, joystick, now);
            half.send_reports();
            result?;
        }
        // SDL shows the one that has sent something last. The empty one is of
        // more use.
        let batteries = self.0.iter().filter_map(|half| half.driver.battery());
        if let Some(battery) = batteries.min_by_key(|battery| battery.percent) {
            joystick.send_battery(battery);
        }
        Ok(())
    }

    fn set_player(&mut self, _device: &dyn HidDevice, player: usize) {
        for half in &mut self.0 {
            half.driver.set_player(&*half.device, player);
        }
    }

    fn set_sensors_enabled(&mut self, _device: &dyn HidDevice, is_enabled: bool) -> io::Result<()> {
        self.with_both(|driver, device| driver.set_sensors_enabled(device, is_enabled))
    }

    fn send_effect(&mut self, _device: &dyn HidDevice, data: &[u8]) -> io::Result<()> {
        self.with_both(|driver, device| driver.send_effect(device, data))
    }

    fn can_set_light(&self) -> bool {
        self.0.iter().any(Gamepad::can_set_light)
    }

    fn set_light(&mut self, _device: &dyn HidDevice, color: [u8; 3]) -> io::Result<()> {
        self.with_both(|driver, device| {
            if driver.can_set_light() {
                driver.set_light(device, color)
            } else {
                Err(io::ErrorKind::Unsupported.into())
            }
        })
    }

    fn can_rumble(&self) -> bool {
        self.0.iter().any(Gamepad::can_rumble)
    }

    fn rumble(&mut self, low: u16, high: u16) -> Option<Vec<u8>> {
        let mut has_worked = false;
        for half in &mut self.0 {
            if let Some(report) = half.driver.rumble(low, high) {
                half.send_report(report);
                has_worked = true;
            }
        }
        has_worked.then(Vec::new)
    }

    fn rumble_resend(&self) -> Duration {
        let halves = self.0.iter().map(|half| half.driver.rumble_resend());
        halves.min().unwrap_or(Duration::MAX)
    }

    fn take_halves(&mut self) -> Vec<Gamepad> {
        let mut halves = std::mem::take(&mut self.0);
        for half in &mut halves {
            half.driver.set_paired(false);
        }
        halves
    }
}

impl Gamepad {
    /// Whether this is a Joy-Con for the left hand (0) or the right one (1).
    pub(crate) fn joycon_side(&self) -> Option<usize> {
        if self.info.source != Source::Hid || self.info.vendor_id != VENDOR_NINTENDO {
            return None;
        }
        [SWITCH_JOYCON_LEFT, SWITCH_JOYCON_RIGHT]
            .iter()
            .position(|&product_id| product_id == self.info.product_id)
    }

    /// Makes one gamepad of a left and a right Joy-Con.
    pub(crate) fn pair(
        id: GamepadId,
        halves: [Gamepad; 2],
        player: usize,
        shared: Shared<'_>,
    ) -> Self {
        let is_bluetooth = halves.iter().any(|half| half.bus() == Bus::Bluetooth);
        let info = HidInfo {
            path: "nintendo_joycons_combined".to_owned(),
            vendor_id: VENDOR_NINTENDO,
            product_id: SWITCH_JOYCON_PAIR,
            manufacturer: "Nintendo".to_owned(),
            product: "Switch Joy-Con (L/R)".to_owned(),
            bus: if is_bluetooth {
                Bus::Bluetooth
            } else {
                Bus::Usb
            },
            ..Default::default()
        };
        let serials: Vec<_> = halves.iter().filter_map(Gamepad::serial).collect();
        let start = Start {
            serial: Some(serials.join(",")),
            driver: Box::new(Pair(halves.into())),
            name: None,
            kind: Some(GamepadKind::JoyConPair),
            ids: None,
            guid_type: 0,
            guid_version: None,
            mapping: None,
        };
        Self::new(id, info, Arc::new(NoDevice), start, player, shared)
    }

    /// Takes a pair apart. Empty if this is none.
    pub(crate) fn take_halves(&mut self) -> Vec<Self> {
        self.driver.take_halves()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Gamepads;
    use crate::drivers::switch::tests::{answers, full};
    use crate::hid::fake::{FakeDevice, FakeSystem};

    struct Setup {
        system: Arc<FakeSystem>,
        gamepads: Gamepads,
        left: Arc<FakeDevice>,
        right: Arc<FakeDevice>,
    }

    fn joycon(model: u8, path: &str) -> (HidInfo, Arc<FakeDevice>) {
        let device = Arc::new(FakeDevice::default());
        device.answer(answers(model));
        let info = HidInfo {
            path: path.to_owned(),
            vendor_id: VENDOR_NINTENDO,
            product_id: SWITCH_JOYCON_LEFT + u16::from(model) - 1,
            bus: Bus::Bluetooth,
            ..Default::default()
        };
        (info, device)
    }

    fn setup() -> Setup {
        let system = Arc::new(FakeSystem::default());
        let (info, left) = joycon(1, "left");
        system.plug(info, &left);
        let (info, right) = joycon(2, "right");
        system.plug(info, &right);
        let gamepads = Gamepads::with_backend(Box::new(system.clone()));
        Setup {
            system,
            gamepads,
            left,
            right,
        }
    }

    fn update(gamepads: &mut Gamepads, ms: u64) {
        gamepads.update_at(Duration::from_millis(ms));
    }

    fn kinds(gamepads: &Gamepads) -> Vec<GamepadKind> {
        gamepads.iter().map(Gamepad::kind).collect()
    }

    fn events(gamepads: &mut Gamepads) -> Vec<EventKind> {
        std::iter::from_fn(|| gamepads.next_event())
            .map(|event| event.kind)
            .collect()
    }

    fn pressed(gamepads: &Gamepads) -> Vec<Button> {
        let gamepad = gamepads.iter().next().unwrap();
        let buttons = Button::ALL.iter().copied();
        buttons
            .filter(|&button| gamepad.is_pressed(button))
            .collect()
    }

    #[test]
    fn two_are_one_gamepad() {
        let mut setup = setup();
        let gamepads = &mut setup.gamepads;
        // Nobody hears of the halves.
        assert_eq!(events(gamepads), [EventKind::Added]);
        assert_eq!(kinds(gamepads), [GamepadKind::JoyConPair]);
        let gamepad = gamepads.iter().next().unwrap();
        assert_eq!(gamepad.name(), "Nintendo Switch Joy-Con (L/R)");
        let serial = "01-02-03-04-05-06";
        assert_eq!(gamepad.serial(), Some(&*format!("{serial},{serial}")));
        assert_eq!(gamepad.bus(), Bus::Bluetooth);
        assert!(gamepad.can_rumble());
        assert!(gamepad.has_button(Button::LeftPaddle2));

        let cases = [
            (0, (4, 0x01), Button::Back),
            (0, (4, 0x08), Button::LeftStick),
            (0, (4, 0x20), Button::Misc1),
            (0, (5, 0x01), Button::DpadDown),
            (0, (5, 0x02), Button::DpadUp),
            (0, (5, 0x04), Button::DpadRight),
            (0, (5, 0x08), Button::DpadLeft),
            (0, (5, 0x10), Button::LeftPaddle2),
            (0, (5, 0x20), Button::LeftPaddle1),
            (0, (5, 0x40), Button::LeftShoulder),
            (1, (3, 0x01), Button::West),
            (1, (3, 0x02), Button::North),
            (1, (3, 0x04), Button::South),
            (1, (3, 0x08), Button::East),
            (1, (3, 0x10), Button::RightPaddle1),
            (1, (3, 0x20), Button::RightPaddle2),
            (1, (3, 0x40), Button::RightShoulder),
            (1, (4, 0x02), Button::Start),
            (1, (4, 0x04), Button::RightStick),
        ];
        for (side, bit, button) in cases {
            let device = [&setup.left, &setup.right][side];
            device.push(&full(&[bit]));
            update(gamepads, 1);
            assert_eq!(pressed(gamepads), [button]);
            device.push(&full(&[]));
            update(gamepads, 1);
            assert_eq!(pressed(gamepads), []);
        }

        // Both sticks are up, and both triggers down.
        setup.left.push(&full(&[(5, 0x80), (7, 0x0d), (8, 0xff)]));
        setup
            .right
            .push(&full(&[(3, 0x80), (10, 0x0d), (11, 0xff)]));
        update(gamepads, 2);
        let gamepad = gamepads.iter().next().unwrap();
        for axis in [Axis::LeftTrigger, Axis::RightTrigger] {
            assert_eq!(gamepad.axis(axis), 32767);
        }
        for axis in [Axis::LeftY, Axis::RightY] {
            assert_eq!(gamepad.axis(axis), -32768);
        }
    }

    #[test]
    fn simple_reports_of_both() {
        let mut setup = setup();
        let gamepads = &mut setup.gamepads;
        // To the player, left is down for a sideways left Joy-Con.
        let middle = [0, 0x80, 0, 0x80, 0, 0x80, 0, 0x80];
        let report = |a, b, stick| [&[0x3f, a, b, stick][..], &middle].concat();
        setup.left.push(&report(0x01, 0x80, 0));
        setup.right.push(&report(0x01, 0x40, 0));
        update(gamepads, 1);
        let expected = [Button::East, Button::RightShoulder, Button::DpadLeft];
        assert_eq!(pressed(gamepads), expected);
        let gamepad = gamepads.iter().next().unwrap();
        assert_eq!(gamepad.axis(Axis::LeftTrigger), 32767);
        assert_eq!(gamepad.axis(Axis::LeftX), 32767);
        assert_eq!(gamepad.axis(Axis::RightX), -32768);
        assert_eq!(gamepad.axis(Axis::LeftY), 0);
    }

    #[test]
    fn sensors_battery_and_rumble() {
        let mut setup = setup();
        let gamepads = &mut setup.gamepads;
        let gamepad = gamepads.iter_mut().next().unwrap();
        for sensor in [Sensor::Accelerometer, Sensor::LeftAccelerometer] {
            assert!(gamepad.has_sensor(sensor));
            gamepad.set_sensor_enabled(sensor, true).unwrap();
        }
        assert!(gamepad.has_sensor(Sensor::RightGyroscope));
        assert_eq!(gamepad.sensor(Sensor::RightAccelerometer), None);
        // Both lie flat, for which the right one has the other sign.
        for (device, up, level) in [(&setup.left, 4096i16, 0x80), (&setup.right, -4096, 0x20)] {
            let mut report = full(&[(2, level)]);
            for sample in 0..3 {
                let at = 13 + sample * 12;
                report[at + 4..at + 6].copy_from_slice(&up.to_le_bytes());
            }
            device.push(&report);
        }
        update(gamepads, 1);
        let gamepad = gamepads.iter_mut().next().unwrap();
        for sensor in [Sensor::Accelerometer, Sensor::LeftAccelerometer] {
            let [x, y, z] = gamepad.sensor(sensor).unwrap();
            assert!((y - 9.80665).abs() < 1e-3 && x == 0.0 && z == 0.0, "{y}");
        }
        assert_eq!(gamepad.battery().unwrap().percent, 25);

        for device in [&setup.left, &setup.right] {
            device.written.lock().unwrap().clear();
        }
        gamepad.rumble(65535, 0, None).unwrap();
        drop(setup.gamepads);
        for device in [setup.left, setup.right] {
            let written = device.written.lock().unwrap();
            assert!(written.iter().any(|report| report[0] == 0x10));
        }
    }

    #[test]
    fn one_can_leave_and_come_back() {
        let mut setup = setup();
        let gamepads = &mut setup.gamepads;
        events(gamepads);
        setup.system.unplug("right");
        update(gamepads, 1);
        assert_eq!(events(gamepads), [EventKind::Removed]);
        setup.left.push(&full(&[]));
        update(gamepads, 2);
        assert_eq!(kinds(gamepads), [GamepadKind::JoyConLeft]);
        // It is held sideways now.
        setup.left.push(&full(&[(5, 0x08)]));
        update(gamepads, 3);
        assert_eq!(pressed(gamepads), [Button::South]);
        events(gamepads);

        let (info, right) = joycon(2, "right");
        setup.system.plug(info, &right);
        update(gamepads, 4);
        assert_eq!(kinds(gamepads), [GamepadKind::JoyConPair]);
        let events = events(gamepads);
        assert_eq!(
            events[events.len() - 2..],
            [EventKind::Removed, EventKind::Added]
        );
    }

    #[test]
    fn one_that_is_silent_leaves_the_other() {
        let mut setup = setup();
        let gamepads = &mut setup.gamepads;
        for ms in [0, 1000, 2000, 3000, 4000] {
            setup.left.push(&full(&[]));
            update(gamepads, ms);
        }
        assert_eq!(kinds(gamepads), [GamepadKind::JoyConLeft]);
        setup.right.push(&full(&[]));
        setup.left.push(&full(&[]));
        update(gamepads, 4001);
        assert_eq!(kinds(gamepads), [GamepadKind::JoyConPair]);
    }

    #[test]
    fn pairs_can_be_turned_off() {
        let mut setup = setup();
        let gamepads = &mut setup.gamepads;
        gamepads.set_joycon_pairs(false);
        assert_eq!(gamepads.iter().count(), 0);
        for device in [&setup.left, &setup.right] {
            device.push(&full(&[]));
        }
        update(gamepads, 1);
        let expected = [GamepadKind::JoyConLeft, GamepadKind::JoyConRight];
        assert_eq!(kinds(gamepads), expected);
        gamepads.set_joycon_pairs(true);
        update(gamepads, 2);
        assert_eq!(kinds(gamepads), [GamepadKind::JoyConPair]);
    }
}
