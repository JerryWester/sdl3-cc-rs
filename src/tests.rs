//! Tests of everything together, on a system with made-up devices.

use std::sync::Arc;
use std::sync::atomic::Ordering;

use super::*;
use crate::drivers::browser;
use crate::drivers::evdev::code::*;
use crate::drivers::evdev::*;
use crate::hid::Source;
use crate::hid::fake::{FakeDevice, FakeSystem};
use crate::ids::*;

fn ms(milliseconds: u64) -> Duration {
    Duration::from_millis(milliseconds)
}

fn info(path: &str) -> HidInfo {
    HidInfo {
        path: path.to_owned(),
        vendor_id: VENDOR_8BITDO,
        product_id: ULTIMATE_2_WIRELESS,
        version: 0x0114,
        manufacturer: "8BitDo".to_owned(),
        product: "Ultimate 2 Wireless".to_owned(),
        bus: Bus::Usb,
        ..Default::default()
    }
}

/// A report with nothing pressed, changed at some bytes.
fn report(changes: &[(usize, u8)]) -> Vec<u8> {
    let mut report = vec![0; 34];
    report[..8].copy_from_slice(&[0x04, 0x0f, 0x7f, 0x7f, 0x7f, 0x7f, 0, 0]);
    for &(byte, value) in changes {
        report[byte] = value;
    }
    report
}

fn device() -> Arc<FakeDevice> {
    let device = Arc::new(FakeDevice::default());
    device.push(&report(&[]));
    device
}

fn setup() -> (Arc<FakeSystem>, Arc<FakeDevice>, Gamepads) {
    let (system, device) = (Arc::new(FakeSystem::default()), device());
    system.plug(info("one"), &device);
    let gamepads = Gamepads::with_backend(Box::new(system.clone()));
    (system, device, gamepads)
}

fn events(gamepads: &mut Gamepads) -> Vec<EventKind> {
    std::iter::from_fn(|| gamepads.next_event())
        .map(|event| event.kind)
        .collect()
}

fn button(button: Button, pressed: bool) -> EventKind {
    EventKind::Button { button, pressed }
}

#[test]
fn a_press_becomes_an_event_and_a_state() {
    let (_, device, mut gamepads) = setup();
    assert_eq!(events(&mut gamepads), [EventKind::Added]);
    // PL and L4, which Windows has no names for, and up on the pad.
    device.push(&report(&[
        (8, 0x20),
        (10, 0x01),
        (1, 0),
        (2, 255),
        (7, 255),
    ]));
    gamepads.update_at(ms(1));
    let gamepad = gamepads.iter().next().unwrap();
    assert_eq!(gamepad.name(), "8Bitdo Ultimate 2 Wireless Controller");
    let pressed: Vec<_> = Button::ALL
        .iter()
        .filter(|&&button| gamepad.is_pressed(button))
        .collect();
    assert_eq!(
        pressed,
        [&Button::DpadUp, &Button::LeftPaddle1, &Button::LeftPaddle2]
    );
    assert_eq!(gamepad.axis(Axis::LeftX), 32767);
    assert_eq!(gamepad.axis(Axis::LeftTrigger), 32767);
    assert_eq!(gamepad.axis(Axis::RightTrigger), 0);
    assert_eq!(gamepad.axis_f32(Axis::LeftX), 1.0);
    assert_eq!(gamepad.label(Button::East), Some(ButtonLabel::B));

    let events = events(&mut gamepads);
    let buttons: Vec<_> = events
        .iter()
        .filter(|kind| matches!(kind, EventKind::Button { .. }))
        .collect();
    assert_eq!(
        buttons,
        [
            &button(Button::DpadUp, true),
            &button(Button::LeftPaddle2, true),
            &button(Button::LeftPaddle1, true)
        ]
    );
    assert!(events.contains(&EventKind::Axis {
        axis: Axis::LeftTrigger,
        value: 32767
    }));
    assert!(
        !events
            .iter()
            .any(|kind| matches!(kind, EventKind::RawButton { .. } | EventKind::Sensor { .. }))
    );
}

#[test]
fn a_lost_controller_lets_go() {
    let (system, device, mut gamepads) = setup();
    device.push(&report(&[(8, 0x01), (6, 255), (9, 0x10)]));
    gamepads.update_at(ms(1));
    events(&mut gamepads);

    // Reading fails before the system has noticed.
    device.is_gone.store(true, Ordering::Relaxed);
    gamepads.update_at(ms(2));
    assert_eq!(
        events(&mut gamepads),
        [
            EventKind::Axis {
                axis: Axis::RightTrigger,
                value: 0
            },
            button(Button::South, false),
            button(Button::Guide, false),
            EventKind::Removed
        ]
    );
    assert_eq!(gamepads.iter().count(), 0);
    // It isn't opened again until something changes.
    gamepads.update_at(ms(3));
    assert_eq!(system.opened.load(Ordering::Relaxed), 1);

    system.unplug("one");
    system.plug(info("one"), &self::device());
    gamepads.update_at(ms(4));
    let event = gamepads.next_event().unwrap();
    assert_eq!((event.kind, event.gamepad.0), (EventKind::Added, 2));
}

#[test]
fn controllers_come_and_go() {
    let (system, _, mut gamepads) = setup();
    system.plug(info("two"), &device());
    system.plug(
        HidInfo {
            vendor_id: 0x1234,
            ..info("unknown")
        },
        &device(),
    );
    gamepads.update_at(ms(1));
    assert_eq!(events(&mut gamepads), [EventKind::Added; 2]);
    system.unplug("one");
    gamepads.update_at(ms(2));
    assert_eq!(events(&mut gamepads), [EventKind::Removed]);
    let paths: Vec<_> = gamepads.iter().map(Gamepad::path).collect();
    assert_eq!(paths, ["two"]);
}

#[test]
fn guide_stays_pressed_for_a_while() {
    let (_, device, mut gamepads) = setup();
    events(&mut gamepads);
    device.push(&report(&[(9, 0x10)]));
    device.push(&report(&[]));
    gamepads.update_at(ms(1000));
    gamepads.update_at(ms(1249));
    let guide = |events: Vec<EventKind>| -> Vec<EventKind> {
        let events = events.into_iter();
        events
            .filter(|kind| matches!(kind, EventKind::Button { .. }))
            .collect()
    };
    assert_eq!(guide(events(&mut gamepads)), [button(Button::Guide, true)]);
    gamepads.update_at(ms(1250));
    assert_eq!(guide(events(&mut gamepads)), [button(Button::Guide, false)]);
}

#[test]
fn rumble_ends_and_is_repeated() {
    let (_, device, mut gamepads) = setup();
    // The thread needs a moment for each report.
    let wait_for = |count: usize| {
        for _ in 0..500 {
            if device.written.lock().unwrap().len() >= count {
                break;
            }
            std::thread::sleep(ms(5));
        }
        device.written.lock().unwrap().clone()
    };
    let gamepad = gamepads.iter_mut().next().unwrap();
    assert!(gamepad.can_rumble());
    assert!(matches!(
        gamepad.rumble_triggers(1, 1, None),
        Err(Error::Unsupported)
    ));
    let start = gamepads.epoch.elapsed();
    let gamepad = gamepads.iter_mut().next().unwrap();
    gamepad.rumble(0xffff, 0x8000, ms(3000)).unwrap();
    let on = vec![5, 255, 128, 0, 0];
    let off = vec![5, 0, 0, 0, 0];
    assert_eq!(wait_for(1), std::slice::from_ref(&on));
    gamepads.update_at(start + ms(1000));
    assert_eq!(wait_for(1).len(), 1);
    gamepads.update_at(start + ms(2900));
    assert_eq!(wait_for(2), [on.clone(), on.clone()]);
    gamepads.update_at(start + ms(9000));
    assert_eq!(wait_for(3), [on.clone(), on.clone(), off.clone()]);

    // The end of the program stops it too.
    let gamepad = gamepads.iter_mut().next().unwrap();
    gamepad.rumble(0xffff, 0x8000, None).unwrap();
    wait_for(4);
    drop(gamepads);
    assert_eq!(device.written.lock().unwrap()[3..], [on, off]);
}

#[test]
fn sensors_only_when_wanted() {
    let (_, device, mut gamepads) = setup();
    let gamepad = gamepads.iter_mut().next().unwrap();
    assert!(gamepad.has_sensor(Sensor::Gyroscope));
    assert_eq!(gamepad.sensor(Sensor::Gyroscope), None);
    gamepad.set_sensor_enabled(Sensor::Gyroscope, true).unwrap();
    device.push(&report(&[]));
    device.push(&report(&[]));
    gamepads.update_at(ms(1));
    let times: Vec<_> = events(&mut gamepads)
        .into_iter()
        .filter_map(|kind| match kind {
            EventKind::Sensor {
                sensor,
                sensor_time,
                ..
            } => Some((sensor, sensor_time)),
            _ => None,
        })
        .collect();
    let gyroscope = |time| (Sensor::Gyroscope, ms(time));
    assert_eq!(times, [gyroscope(0), gyroscope(1)]);
}

#[test]
fn mappings_can_change_while_in_use() {
    let (_, device, mut gamepads) = setup();
    device.push(&report(&[(8, 0x01)]));
    gamepads.update_at(ms(1));
    events(&mut gamepads);

    let gamepad = gamepads.iter().next().unwrap();
    let line = gamepad.mapping();
    assert!(line.starts_with("0300"), "{line}");
    let line = line
        .replace(",*,", ",Mine,")
        .replace(",a:b0,", ",a:b1,")
        .replace(",b:b1,", ",b:b0,");
    assert_ne!(line, gamepad.mapping());
    assert!(gamepads.add_mapping(&line).unwrap());
    assert_eq!(
        events(&mut gamepads),
        [button(Button::South, false), EventKind::Remapped]
    );
    let gamepad = gamepads.iter().next().unwrap();
    assert_eq!(gamepad.name(), "Mine");
    device.push(&report(&[(8, 0x01)]));
    gamepads.update_at(ms(2));
    assert_eq!(events(&mut gamepads), [button(Button::East, true)]);
    // The same again is no change.
    gamepads.add_mapping(&line).unwrap();
    assert_eq!(events(&mut gamepads), []);
}

#[test]
fn raw_events_and_focus() {
    let (_, device, mut gamepads) = setup();
    events(&mut gamepads);
    gamepads.set_raw_events(true);
    device.push(&report(&[(8, 0x02), (14, 50)]));
    gamepads.update_at(ms(1));
    let battery = Battery {
        state: PowerState::Discharging,
        percent: 50,
    };
    assert_eq!(
        events(&mut gamepads),
        [
            EventKind::RawButton {
                button: 1,
                pressed: true
            },
            button(Button::East, true),
            EventKind::Battery(battery)
        ]
    );
    gamepads.set_raw_events(false);
    gamepads.set_input_enabled(false);
    device.push(&report(&[(8, 0x01), (14, 50)]));
    gamepads.update_at(ms(2));
    assert_eq!(events(&mut gamepads), [button(Button::East, false)]);
    assert_eq!(gamepads.iter().next().unwrap().battery(), Some(battery));
}

fn xinput_info(product_id: u16) -> HidInfo {
    HidInfo {
        path: "XInput#0".to_owned(),
        vendor_id: VENDOR_8BITDO,
        product_id,
        version: 0x0114,
        product: "XInput Controller #1".to_owned(),
        source: Source::XInput(1),
        ..Default::default()
    }
}

#[test]
fn xinput_controllers_work_like_others() {
    let (system, device) = (
        Arc::new(FakeSystem::default()),
        Arc::new(FakeDevice::default()),
    );
    system.plug(xinput_info(0x310b), &device);
    let mut gamepads = Gamepads::with_backend(Box::new(system));
    let gamepad = gamepads.iter().next().unwrap();
    assert_eq!(gamepad.name(), "XInput Controller #1");
    assert_eq!(gamepad.kind(), GamepadKind::XboxOne);
    assert!(
        gamepad
            .guid()
            .to_string()
            .ends_with("c82d00000b31000014017801")
    );
    assert!(!gamepad.has_button(Button::LeftPaddle1));
    for &axis in Axis::ALL {
        assert_eq!(gamepad.axis(axis), 0, "{axis:?}");
    }
    events(&mut gamepads);

    // A, Guide, left and up. The left trigger is pulled and both sticks are up.
    let mut report = [0; 14];
    report[..4].copy_from_slice(&[0x05, 0x14, 255, 0]);
    report[6..8].copy_from_slice(&i16::MAX.to_le_bytes());
    report[10..12].copy_from_slice(&i16::MAX.to_le_bytes());
    report[12..].copy_from_slice(&[3, 2]);
    device.push(&report);
    gamepads.update_at(ms(1));
    let gamepad = gamepads.iter_mut().next().unwrap();
    let pressed: Vec<_> = Button::ALL
        .iter()
        .filter(|&&button| gamepad.is_pressed(button))
        .collect();
    assert_eq!(
        pressed,
        [
            &Button::South,
            &Button::Guide,
            &Button::DpadUp,
            &Button::DpadLeft
        ]
    );
    assert_eq!(gamepad.axis(Axis::LeftTrigger), 32767);
    assert_eq!(gamepad.axis(Axis::RightTrigger), 0);
    assert_eq!(gamepad.axis(Axis::LeftX), 0);
    assert_eq!(gamepad.axis(Axis::LeftY), -32768);
    assert_eq!(gamepad.axis(Axis::RightY), -32768);
    let battery = Battery {
        state: PowerState::Discharging,
        percent: 70,
    };
    assert_eq!(gamepad.battery(), Some(battery));

    gamepad.rumble(0x1234, 0x5678, None).unwrap();
    drop(gamepads);
    let written = device.written.lock().unwrap();
    assert_eq!(written.last().unwrap(), &[0; 5]);
    assert!(written.len() == 1 || written[0] == [0, 0x34, 0x12, 0x78, 0x56]);
}

#[test]
fn own_drivers_are_better_than_xinput() {
    let system = Arc::new(FakeSystem::default());
    system.plug(info("one"), &device());
    system.plug(xinput_info(ULTIMATE_2_WIRELESS), &device());
    let gamepads = Gamepads::with_backend(Box::new(system));
    let paths: Vec<_> = gamepads.iter().map(Gamepad::path).collect();
    assert_eq!(paths, ["one"]);
}

#[test]
fn xinput_can_have_another_mapping() {
    let system = Arc::new(FakeSystem::default());
    system.plug(xinput_info(0x310b), &Arc::new(FakeDevice::default()));
    let mut gamepads = Gamepads::with_backend(Box::new(system));
    gamepads.add_mapping("xinput,Pad,a:b1,b:b0,").unwrap();
    let gamepad = gamepads.iter().next().unwrap();
    assert_eq!(gamepad.name(), "Pad");
    assert!(!gamepad.has_button(Button::West));
}

fn generic(product_id: u16) -> (Arc<FakeDevice>, Gamepads) {
    let (system, device) = (
        Arc::new(FakeSystem::default()),
        Arc::new(FakeDevice::default()),
    );
    // Six axes, 13 buttons, a hat, and rumble.
    device.set_feature(&[0, 6, 13, 1, 1]);
    let info = HidInfo {
        path: "DirectInput#one".to_owned(),
        vendor_id: 0x046d,
        product_id,
        manufacturer: "Maker".to_owned(),
        product: "Pad".to_owned(),
        bus: Bus::Bluetooth,
        source: Source::DirectInput,
        ..Default::default()
    };
    system.plug(info, &device);
    let gamepads = Gamepads::with_backend(Box::new(system));
    (device, gamepads)
}

#[test]
fn generic_controllers_use_known_mappings() {
    // Logitech Dual Action, or F310 with the switch at D.
    let (device, mut gamepads) = generic(0xc216);
    let gamepad = gamepads.iter().next().unwrap();
    assert!(gamepad.has_mapping());
    assert!(gamepad.can_rumble());
    assert!(gamepad.guid().to_string().starts_with("0300"));
    assert!(
        gamepad
            .guid()
            .to_string()
            .ends_with("6d04000016c2000000000000")
    );
    events(&mut gamepads);
    // The state at the start is no movement.
    device.push(&[0, 0, 0, 0]);
    gamepads.update_at(ms(1));
    assert_eq!(events(&mut gamepads), []);
    device.push(&[1, 1, 128, 0]);
    device.push(&[0, 0, 0xff, 0x7f]);
    device.push(&[2, 0, 0x28, 0x23]);
    device.push(&[9, 9, 9, 9]);
    gamepads.update_at(ms(2));
    let gamepad = gamepads.iter().next().unwrap();
    assert!(gamepad.is_pressed(Button::South));
    assert!(gamepad.is_pressed(Button::DpadRight));
    assert_eq!(gamepad.axis(Axis::LeftX), 32767);
}

#[test]
fn unknown_controllers_can_get_a_mapping() {
    let (device, mut gamepads) = generic(0x0001);
    let gamepad = gamepads.iter().next().unwrap();
    assert!(!gamepad.has_mapping());
    assert_eq!(gamepad.joystick().buttons().len(), 13);
    let guid = gamepad.guid();
    device.push(&[1, 12, 1, 0]);
    gamepads.update_at(ms(1));
    let gamepad = gamepads.iter().next().unwrap();
    assert!(gamepad.joystick().buttons()[12]);
    assert!(!gamepad.is_pressed(Button::South));
    gamepads
        .add_mapping(&format!("{guid},My pad,a:b11,"))
        .unwrap();
    device.push(&[1, 11, 1, 0]);
    gamepads.update_at(ms(2));
    let gamepad = gamepads.iter().next().unwrap();
    assert!(gamepad.is_pressed(Button::South));
    assert_eq!(gamepad.name(), "My pad");
}

#[test]
fn a_dongle_comes_without_a_controller() {
    let (system, device) = (
        Arc::new(FakeSystem::default()),
        Arc::new(FakeDevice::default()),
    );
    let dongle = HidInfo {
        path: "dongle".to_owned(),
        vendor_id: VENDOR_VALVE,
        product_id: STEAM_PROTEUS_DONGLE,
        interface: Some(2),
        ..Default::default()
    };
    system.plug(dongle, &device);
    let mut gamepads = Gamepads::with_backend(Box::new(system.clone()));
    let state = |buttons: u32| {
        let mut report = vec![0; 46];
        report[0] = 0x42;
        report[2..6].copy_from_slice(&buttons.to_le_bytes());
        report
    };
    assert_eq!(events(&mut gamepads), []);
    assert_eq!(gamepads.iter().count(), 0);

    device.push(&[0x79, 2]);
    device.push(&state(1));
    gamepads.update_at(ms(1));
    assert_eq!(events(&mut gamepads), [EventKind::Added]);
    gamepads.update_at(ms(2));
    assert_eq!(events(&mut gamepads), [button(Button::South, true)]);
    let gamepad = gamepads.iter_mut().next().unwrap();
    assert_eq!(gamepad.name(), "Steam Controller");
    assert_eq!(gamepad.kind(), GamepadKind::Steam);
    let first = gamepad.id();
    // It is told to be no mouse, at once and then every 3 seconds.
    assert_eq!(device.features_sent.lock().unwrap().len(), 1);
    gamepad.set_sensor_enabled(Sensor::Gyroscope, true).unwrap();
    gamepad
        .set_sensor_enabled(Sensor::Accelerometer, true)
        .unwrap();
    gamepads.update_at(ms(3002));
    let sent = device.features_sent.lock().unwrap().clone();
    assert_eq!(sent.len(), 3);
    assert_eq!(sent[0][..7], [1, 0x87, 3, 9, 0, 0, 0]);
    assert_eq!(sent[2][..9], [1, 0x87, 6, 9, 0, 0, 48, 0x18, 0]);

    // Turned off, then on again with something pressed from before.
    device.push(&[0x79, 1]);
    gamepads.update_at(ms(3003));
    let expected = [button(Button::South, false), EventKind::Removed];
    assert_eq!(events(&mut gamepads), expected);
    assert!(gamepads.get(first).is_none());
    device.push(&state(0));
    gamepads.update_at(ms(3004));
    assert_eq!(events(&mut gamepads), [EventKind::Added]);
    let gamepad = gamepads.iter().next().unwrap();
    assert_ne!(gamepad.id(), first);
    assert_eq!(gamepad.sensor(Sensor::Gyroscope), None);

    system.unplug("dongle");
    gamepads.update_at(ms(3005));
    assert_eq!(events(&mut gamepads), [EventKind::Removed]);
}

#[test]
fn a_cable_is_better_than_bluetooth() {
    let system = Arc::new(FakeSystem::default());
    let dualsense = |path: &str, bus| HidInfo {
        path: path.to_owned(),
        vendor_id: VENDOR_SONY,
        product_id: DS5,
        serial: "A1B2C3D4E5F6".to_owned(),
        bus,
        ..Default::default()
    };
    let bluetooth = Arc::new(FakeDevice::default());
    system.plug(dualsense("bluetooth", Bus::Bluetooth), &bluetooth);
    let mut gamepads = Gamepads::with_backend(Box::new(system.clone()));
    let path = |gamepads: &Gamepads| -> Vec<String> {
        gamepads
            .iter()
            .map(|gamepad| gamepad.path().to_owned())
            .collect()
    };
    assert_eq!(path(&gamepads), ["bluetooth"]);
    assert_eq!(events(&mut gamepads), [EventKind::Added]);
    let gamepad = gamepads.iter().next().unwrap();
    assert_eq!(gamepad.name(), "DualSense Wireless Controller");
    assert_eq!(gamepad.kind(), GamepadKind::Ps5);
    assert!(gamepad.has_button(Button::Touchpad));

    let usb = Arc::new(FakeDevice::default());
    system.plug(dualsense("usb", Bus::Usb), &usb);
    gamepads.update_at(ms(1));
    gamepads.update_at(ms(2));
    assert_eq!(path(&gamepads), ["usb"]);
    let expected = [EventKind::Added, EventKind::Removed];
    assert_eq!(events(&mut gamepads), expected);

    system.unplug("usb");
    gamepads.update_at(ms(3));
    // The other one can still be listed without being there.
    gamepads.update_at(ms(4));
    assert_eq!(gamepads.iter().count(), 0);
    bluetooth.push(&[1, 128, 128, 128, 128, 8, 0, 0, 0, 0]);
    gamepads.update_at(ms(5));
    assert_eq!(path(&gamepads), ["bluetooth"]);
    let expected = [EventKind::Removed, EventKind::Added];
    assert_eq!(events(&mut gamepads), expected);
}

#[test]
fn windows_reads_what_the_drivers_cannot() {
    // It could be for a PlayStation, but says that it isn't.
    let hid = HidInfo {
        path: "hid".to_owned(),
        vendor_id: 0x0f0d,
        product_id: 0xfffe,
        ..Default::default()
    };
    let other = HidInfo {
        path: "directinput".to_owned(),
        source: Source::DirectInput,
        ..hid.clone()
    };
    let system = Arc::new(FakeSystem::default());
    let device = Arc::new(FakeDevice::default());
    device.set_feature(&[0, 6, 13, 1, 1]);
    // The order must not matter.
    system.plug(other, &device);
    system.plug(hid, &Arc::new(FakeDevice::default()));
    let mut gamepads = Gamepads::with_backend(Box::new(system.clone()));
    let path = |gamepads: &Gamepads| gamepads.iter().map(|g| g.path().to_owned()).next();
    assert_eq!(path(&gamepads).as_deref(), Some("directinput"));
    assert_eq!(gamepads.iter().count(), 1);

    // It isn't asked again when something else changes.
    let opened = system.opened.load(Ordering::Relaxed);
    system.plug(info("one"), &self::device());
    gamepads.update_at(ms(1));
    assert_eq!(gamepads.iter().count(), 2);
    assert_eq!(system.opened.load(Ordering::Relaxed), opened + 1);
}

/// One controller of a model whose mapping its driver has a part in.
fn single(ids: (u16, u16), device: &Arc<FakeDevice>) -> Gamepads {
    let system = Arc::new(FakeSystem::default());
    let mut info = info("one");
    (info.vendor_id, info.product_id) = ids;
    system.plug(info, device);
    Gamepads::with_backend(Box::new(system))
}

#[test]
fn a_gamecube_controller_has_its_own_mapping() {
    let device = Arc::new(FakeDevice::default());
    let rest = [0, 0, 128, 127, 127, 128, 40, 40, 0];
    device.push(&rest);
    device.push(&rest);
    let mut gamepads = single(GAMECUBE_ADAPTERS[0], &device);
    gamepads.update_at(ms(1));
    // X, L pressed all the way, and the stick up, which is 0 here.
    device.push(&[0x11, 0, 128, 0, 127, 128, 216, 40, 0]);
    gamepads.update_at(ms(2));
    let gamepad = gamepads.iter().next().unwrap();
    assert_eq!(gamepad.kind(), GamepadKind::GameCube);
    assert!(gamepad.is_pressed(Button::East) && gamepad.is_pressed(Button::Misc3));
    assert_eq!(gamepad.label(Button::East), Some(ButtonLabel::X));
    assert_eq!(gamepad.axis(Axis::LeftY), -32768);
    assert_eq!(gamepad.axis(Axis::LeftTrigger), 32767);
    assert_eq!(gamepad.axis(Axis::RightTrigger), 0);
}

#[test]
fn an_sinput_controller_says_what_its_buttons_are() {
    let device = Arc::new(FakeDevice::default());
    device.answer(|report| match report[..2] {
        [3, 2] => {
            let mut reply = vec![0; 64];
            reply[..5].copy_from_slice(&[2, 2, 0, 0, 0x10]);
            // PlayStation labels, one stick and only Guide next to Start.
            reply[7] = 0x80;
            reply[16] = 0x04;
            vec![reply]
        }
        _ => vec![],
    });
    let mut gamepads = single(PROGCC, &device);
    let mut state = [0; 64];
    state[0] = 1;
    state[5] = 0x04;
    device.push(&state);
    gamepads.update_at(ms(1));
    let gamepad = gamepads.iter().next().unwrap();
    assert!(gamepad.is_pressed(Button::Guide));
    assert!(gamepad.has_axis(Axis::LeftX) && !gamepad.has_axis(Axis::RightX));
    assert!(gamepad.has_button(Button::Back) && !gamepad.has_button(Button::Misc1));
    assert_eq!(gamepad.label(Button::South), Some(ButtonLabel::Cross));
}

#[test]
fn a_flydigi_controller_has_the_buttons_of_its_model() {
    let device = Arc::new(FakeDevice::default());
    device.answer(|report| {
        let mut reply = vec![0; 32];
        reply[..3].copy_from_slice(&[0x5a, 0xa5, report[3]]);
        // An Apex 5 that programs may have.
        (reply[5], reply[15], reply[16]) = (128, 0x70, 0x31);
        (reply[6], reply[9]) = (1, 1);
        vec![reply]
    });
    let gamepads = single(FLYDIGI_APEX_5, &device);
    let gamepad = gamepads.iter().next().unwrap();
    assert_eq!(gamepad.name(), "Flydigi Apex 5");
    assert!(gamepad.has_button(Button::LeftPaddle2) && gamepad.has_button(Button::Misc3));
    assert!(!gamepad.has_button(Button::Misc4));
}

#[test]
fn a_touchpad_and_a_light() {
    let device = Arc::new(FakeDevice::default());
    device.answer(|report| match report[..2] {
        [3, 2] => {
            let mut reply = vec![0; 64];
            reply[..2].copy_from_slice(&[2, 2]);
            // A touchpad for one finger, and the light.
            reply[5] = 0x03;
            reply[18..20].copy_from_slice(&[1, 1]);
            vec![reply]
        }
        _ => vec![],
    });
    let mut gamepads = single(PROGCC, &device);
    while gamepads.next_event().is_some() {}
    let mut state = [0; 64];
    state[0] = 1;
    state[40] = 0x40;
    device.push(&state);
    gamepads.update_at(ms(1));
    let expected = Finger {
        is_down: true,
        x: 0.5,
        y: 0.5,
        pressure: 0.5,
    };
    let event = gamepads.next_event().unwrap();
    let kind = EventKind::Touch {
        touchpad: 0,
        finger: 0,
        state: expected,
    };
    assert_eq!(event.kind, kind);
    // Without the focus, fingers can only leave.
    gamepads.set_input_enabled(false);
    device.push(&[1; 64]);
    state[40] = 0;
    device.push(&state);
    device.push(&[1; 64]);
    gamepads.update_at(ms(2));
    let gamepad = gamepads.iter_mut().next().unwrap();
    assert_eq!(gamepad.touchpad_count(), 1);
    assert!(!gamepad.fingers(0)[0].is_down);
    assert!(gamepad.fingers(1).is_empty());

    // The same color again is only sent after a while.
    device.written.lock().unwrap().clear();
    for (at, color, count) in [
        (0, [1, 2, 3], 1),
        (4999, [1, 2, 3], 1),
        (5000, [1, 2, 3], 2),
        (5001, [3, 2, 1], 3),
    ] {
        gamepad.set_light_at(color, ms(at)).unwrap();
        assert_eq!(device.written.lock().unwrap().len(), count);
    }
    let result = gamepad.send_effect(&[1, 2, 3]);
    assert!(matches!(result, Err(Error::Unsupported)));
}

/// A controller that Linux reads, with these buttons and axes.
fn evdev_device(keys: &[u16], axes: &[(u16, AxisInfo)]) -> Arc<FakeDevice> {
    let device = Arc::new(FakeDevice::default());
    let mut bits = vec![0; 1 + KEYS_LENGTH];
    bits[0] = FEATURE_KEYS;
    for key in keys {
        bits[1 + usize::from(key / 8)] |= 1 << (key % 8);
    }
    device.set_feature_with_id(&bits);
    device.set_feature_with_id(&evdev_axes(FEATURE_AXES, axes));
    device
}

fn evdev_axes(feature: u8, axes: &[(u16, AxisInfo)]) -> Vec<u8> {
    let mut data = vec![0; 1 + AXES_LENGTH];
    data[0] = feature;
    for &(code, axis) in axes {
        data[1 + usize::from(code) * AXIS_LENGTH..][..AXIS_LENGTH]
            .copy_from_slice(&axis.to_bytes());
    }
    data
}

fn range(min: i32, max: i32) -> AxisInfo {
    AxisInfo {
        min,
        max,
        flat: 128,
        ..Default::default()
    }
}

fn evdev_event(stream: u8, kind: u16, code: u16, value: i32) -> Vec<u8> {
    let mut report = vec![stream];
    report.extend(kind.to_le_bytes());
    report.extend(code.to_le_bytes());
    report.extend(value.to_le_bytes());
    report
}

fn evdev_info(ids: (u16, u16), version: u16) -> HidInfo {
    HidInfo {
        path: "/dev/input/event1".to_owned(),
        vendor_id: ids.0,
        product_id: ids.1,
        version,
        product: "Some pad".to_owned(),
        bus: Bus::Usb,
        source: Source::Evdev(3),
        ..Default::default()
    }
}

const XPAD_KEYS: [u16; 11] = [
    BTN_SOUTH, BTN_EAST, BTN_NORTH, BTN_WEST, BTN_TL, BTN_TR, BTN_SELECT, BTN_START, BTN_MODE,
    BTN_THUMBL, BTN_THUMBR,
];

fn xpad_axes() -> Vec<(u16, AxisInfo)> {
    let stick = range(-32768, 32767);
    let trigger = AxisInfo {
        flat: 0,
        ..range(0, 255)
    };
    vec![
        (ABS_X, stick),
        (ABS_Y, stick),
        (ABS_Z, trigger),
        (ABS_RX, stick),
        (ABS_RY, stick),
        (ABS_RZ, trigger),
        (ABS_HAT0X, range(-1, 1)),
        (ABS_HAT0Y, range(-1, 1)),
    ]
}

fn pressed(gamepads: &Gamepads) -> Vec<Button> {
    let gamepad = gamepads.iter().next().unwrap();
    let buttons = Button::ALL.iter().copied();
    buttons.filter(|&one| gamepad.is_pressed(one)).collect()
}

// SDL's mappings for macOS have this one with other buttons.
#[cfg(not(target_os = "macos"))]
#[test]
fn linux_reads_xbox_controllers() {
    let device = evdev_device(&XPAD_KEYS, &xpad_axes());
    let mut effects = [0; 1 + EFFECTS_LENGTH];
    effects[0] = FEATURE_EFFECTS;
    effects[1 + usize::from(FF_RUMBLE / 8)] = 1 << (FF_RUMBLE % 8);
    device.set_feature_with_id(&effects);
    // Start is held already.
    let mut down = vec![0; 1 + KEYS_LENGTH];
    down[0] = FEATURE_PRESSED;
    down[1 + usize::from(BTN_START / 8)] = 1 << (BTN_START % 8);
    device.set_feature_with_id(&down);
    let system = Arc::new(FakeSystem::default());
    system.plug(evdev_info((0x045e, 0x028e), 0x0114), &device);
    let mut gamepads = Gamepads::with_backend(Box::new(system));

    let gamepad = gamepads.iter().next().unwrap();
    assert_eq!(gamepad.name(), "Xbox 360 Controller");
    assert_eq!(gamepad.kind(), GamepadKind::Xbox360);
    let guid = gamepad.guid().to_string();
    assert!(guid.starts_with("0300"), "{guid}");
    assert!(guid.ends_with("5e0400008e02000014010000"), "{guid}");
    assert!(gamepad.has_button(Button::Guide));
    assert!(!gamepad.has_sensor(Sensor::Gyroscope));
    gamepads.update_at(ms(1));
    assert_eq!(pressed(&gamepads), [Button::Start]);

    for (kind, code, value) in [
        (EV_KEY, BTN_START, 0),
        (EV_KEY, BTN_NORTH, 1),
        (EV_ABS, ABS_HAT0Y, -1),
        (EV_ABS, ABS_X, 32767),
        (EV_ABS, ABS_RZ, 255),
        (EV_SYN, SYN_REPORT, 0),
    ] {
        device.push(&evdev_event(STREAM_MAIN, kind, code, value));
    }
    gamepads.update_at(ms(2));
    // Linux calls it north, but it is X.
    assert_eq!(pressed(&gamepads), [Button::West, Button::DpadUp]);
    let gamepad = gamepads.iter().next().unwrap();
    assert_eq!(gamepad.axis(Axis::LeftX), 32767);
    assert_eq!(gamepad.axis(Axis::RightTrigger), 32767);
    assert_eq!(gamepad.axis(Axis::LeftTrigger), 0);

    let gamepad = gamepads.iter_mut().next().unwrap();
    gamepad.rumble(0x1234, 0xffff, ms(100)).unwrap();
    while device.written.lock().unwrap().is_empty() {
        std::thread::yield_now();
    }
    drop(gamepads);
    let written = device.written.lock().unwrap();
    assert_eq!(written[0], [0, 0x34, 0x12, 0xff, 0xff]);
    assert_eq!(*written.last().unwrap(), [0; 5]);
}

#[test]
fn lost_events_make_linux_ask_again() {
    let device = evdev_device(&XPAD_KEYS, &xpad_axes());
    let system = Arc::new(FakeSystem::default());
    system.plug(evdev_info((0x045e, 0x028e), 0x0114), &device);
    let mut gamepads = Gamepads::with_backend(Box::new(system));
    gamepads.update_at(ms(1));
    let mut down = vec![0; 1 + KEYS_LENGTH];
    down[0] = FEATURE_PRESSED;
    down[1 + usize::from(BTN_EAST / 8)] = 1 << (BTN_EAST % 8);
    device.set_feature_with_id(&down);
    device.push(&evdev_event(STREAM_MAIN, EV_SYN, SYN_DROPPED, 0));
    device.push(&evdev_event(STREAM_MAIN, EV_KEY, BTN_SOUTH, 1));
    gamepads.update_at(ms(2));
    assert_eq!(pressed(&gamepads), []);
    device.push(&evdev_event(STREAM_MAIN, EV_SYN, SYN_REPORT, 0));
    gamepads.update_at(ms(3));
    assert_eq!(pressed(&gamepads), [Button::East]);
}

/// The mapping's fields that a made-up controller gets.
fn linux_mapping(vendor_id: u16, device: &Arc<FakeDevice>) -> String {
    let system = Arc::new(FakeSystem::default());
    system.plug(evdev_info((vendor_id, 0xfffe), 1), device);
    let gamepads = Gamepads::with_backend(Box::new(system));
    let mapping = gamepads.iter().next().unwrap().mapping().to_string();
    mapping.splitn(3, ',').nth(2).unwrap().to_owned()
}

#[test]
fn linux_tells_what_unknown_controllers_have() {
    let usual = linux_mapping(0x1234, &evdev_device(&XPAD_KEYS, &xpad_axes()));
    for field in [
        "a:b0",
        "b:b1",
        "x:b2",
        "y:b3",
        "leftshoulder:b4",
        "back:b6",
        "guide:b8",
        "dpup:h0.1",
        "dpleft:h0.8",
        "leftx:a0",
        "lefttrigger:a2",
        "rightx:a3",
        "righttrigger:a5",
    ] {
        assert!(usual.split(',').any(|one| one == field), "{field}: {usual}");
    }
    assert!(!usual.contains("paddle1"));

    // Sony's have the names of the places, and these have a pad of buttons.
    let mut keys = XPAD_KEYS.to_vec();
    keys.extend([BTN_DPAD_UP, BTN_DPAD_DOWN, BTN_DPAD_LEFT, BTN_DPAD_RIGHT]);
    keys.extend([BTN_GRIPL, BTN_GRIPR, KEY_RECORD]);
    let axes = [(ABS_X, range(0, 255)), (ABS_Y, range(0, 255))];
    let sony = linux_mapping(VENDOR_SONY, &evdev_device(&keys, &axes));
    for field in [
        "x:b3",
        "y:b2",
        "dpup:b11",
        "dpright:b14",
        "paddle1:b16",
        "paddle2:b15",
        "misc1:b17",
    ] {
        assert!(sony.split(',').any(|one| one == field), "{field}: {sony}");
    }
    assert!(!sony.contains("rightx"));

    // Analog shoulders, triggers and pad, as the kernel has it.
    let analog = AxisInfo {
        resolution: 1,
        ..range(0, 255)
    };
    let axes: Vec<_> = (ABS_HAT0X..=ABS_HAT2Y).map(|code| (code, analog)).collect();
    let analog = linux_mapping(0x1234, &evdev_device(&[BTN_SOUTH], &axes));
    for field in [
        "dpup:-a1",
        "dpright:+a0",
        "leftshoulder:a3",
        "rightshoulder:a2",
        "lefttrigger:a5",
        "righttrigger:a4",
    ] {
        assert!(
            analog.split(',').any(|one| one == field),
            "{field}: {analog}"
        );
    }

    // The older numbers of xpad.
    let mut keys = XPAD_KEYS.to_vec();
    keys.extend((0..8).map(|number| BTN_TRIGGER_HAPPY + number));
    let axes = &xpad_axes()[..6];
    let device = evdev_device(&keys, axes);
    device.set_feature_with_id(b"\x06xpad");
    let elite = linux_mapping(VENDOR_MICROSOFT, &device);
    for field in [
        "dpleft:b11",
        "dpup:b13",
        "paddle1:b15",
        "paddle2:b17",
        "paddle3:b16",
    ] {
        assert!(elite.split(',').any(|one| one == field), "{field}: {elite}");
    }

    // A joystick is no gamepad.
    let device = evdev_device(&[BTN_JOYSTICK, BTN_JOYSTICK + 1], &xpad_axes());
    let system = Arc::new(FakeSystem::default());
    system.plug(evdev_info((0x1234, 0xfffe), 1), &device);
    let gamepads = Gamepads::with_backend(Box::new(system));
    let gamepad = gamepads.iter().next().unwrap();
    assert!(!gamepad.has_mapping());
    assert_eq!(gamepad.joystick().buttons().len(), 2);
    assert_eq!(gamepad.joystick().axes().len(), 6);
}

#[test]
fn linux_has_motion_sensors_as_another_device() {
    let device = evdev_device(&XPAD_KEYS, &xpad_axes());
    let axis = |resolution| AxisInfo {
        resolution,
        ..range(-32768, 32767)
    };
    let axes: Vec<_> = (ABS_X..=ABS_RZ)
        .map(|code| (code, axis(if code < ABS_RX { 8192 } else { 1024 })))
        .collect();
    device.set_feature_with_id(&evdev_axes(FEATURE_SENSOR_AXES, &axes));
    let system = Arc::new(FakeSystem::default());
    system.plug(evdev_info((0x1234, 0xfffe), 1), &device);
    let mut gamepads = Gamepads::with_backend(Box::new(system));
    let gamepad = gamepads.iter_mut().next().unwrap();
    for sensor in [Sensor::Gyroscope, Sensor::Accelerometer] {
        gamepad.set_sensor_enabled(sensor, true).unwrap();
    }
    assert_eq!(
        *device.features_sent.lock().unwrap(),
        [[FEATURE_SENSORS_ON, 1]]
    );
    gamepads.update_at(ms(1));
    events(&mut gamepads);
    for (kind, code, value) in [
        (EV_ABS, ABS_Y, -8192),
        (EV_ABS, ABS_RZ, 180 * 1024),
        (EV_MSC, MSC_TIMESTAMP, 4000),
        (EV_SYN, SYN_REPORT, 0),
    ] {
        device.push(&evdev_event(STREAM_SENSORS, kind, code, value));
    }
    gamepads.update_at(ms(2));
    let pi = std::f32::consts::PI;
    let expected = [
        (Sensor::Gyroscope, [0.0, 0.0, pi]),
        (Sensor::Accelerometer, [0.0, -9.80665, 0.0]),
    ];
    let events = events(&mut gamepads);
    assert_eq!(events.len(), 2, "{events:?}");
    for (event, (expected_sensor, expected)) in events.iter().zip(expected) {
        let EventKind::Sensor {
            sensor,
            data,
            sensor_time,
        } = event
        else {
            panic!("{event:?}");
        };
        assert_eq!((*sensor, *sensor_time), (expected_sensor, ms(4)));
        let is_close = data
            .iter()
            .zip(expected)
            .all(|(a, b)| (a - b).abs() < 0.001);
        assert!(is_close, "{data:?}");
    }
}

#[test]
fn linux_helps_out_while_a_device_is_not_allowed() {
    let system = Arc::new(FakeSystem::default());
    let evdev = evdev_info((VENDOR_8BITDO, ULTIMATE_2_WIRELESS), 1);
    system.plug(evdev, &evdev_device(&XPAD_KEYS, &xpad_axes()));
    system.plug(info("one"), &device());
    system.forbidden.lock().unwrap().push("one".to_owned());
    let mut gamepads = Gamepads::with_backend(Box::new(system.clone()));
    let paths = |gamepads: &Gamepads| -> Vec<_> {
        gamepads.iter().map(|one| one.path().to_owned()).collect()
    };
    assert_eq!(paths(&gamepads), ["/dev/input/event1"]);
    events(&mut gamepads);

    system.forbidden.lock().unwrap().clear();
    system.count.fetch_add(1, Ordering::Relaxed);
    gamepads.update_at(ms(1));
    assert_eq!(paths(&gamepads), ["one"]);
    let events = events(&mut gamepads);
    assert!(events.contains(&EventKind::Added) && events.contains(&EventKind::Removed));
    // It stays so.
    system.count.fetch_add(1, Ordering::Relaxed);
    gamepads.update_at(ms(2));
    assert_eq!(paths(&gamepads), ["one"]);
}

/// What `hid::macos` makes of one that has no driver here.
#[test]
fn macos_reads_other_controllers() {
    let device = Arc::new(FakeDevice::default());
    device.set_feature(&[0, 6, 12, 1, 0]);
    let info = HidInfo {
        path: "IOKit:1".to_owned(),
        vendor_id: 0x1234,
        product_id: 0x5678,
        product: "Pad".to_owned(),
        bus: Bus::Bluetooth,
        source: Source::IoKit,
        ..Default::default()
    };
    let system = Arc::new(FakeSystem::default());
    system.plug(info, &device);
    let mut gamepads = Gamepads::with_backend(Box::new(system));
    let gamepad = gamepads.iter().next().unwrap();
    // As SDL does, whatever the connection is.
    let guid = gamepad.guid().to_string();
    assert!(guid.starts_with("0300"), "{guid}");
    assert!(guid.ends_with("341200007856000000000000"), "{guid}");
    assert!(!gamepad.has_mapping());
    let mapping = format!("{guid},Pad,a:b1,leftx:a2,dpup:h0.1,");
    gamepads.add_mapping(&mapping).unwrap();
    device.push(&[1, 1, 1, 0]);
    device.push(&[0, 2, 0xff, 0x7f]);
    device.push(&[2, 0, 0, 0]);
    gamepads.update_at(ms(1));
    assert_eq!(pressed(&gamepads), [Button::South, Button::DpadUp]);
    let gamepad = gamepads.iter().next().unwrap();
    assert_eq!(gamepad.axis(Axis::LeftX), 32767);
}

/// One that a browser on Windows reads.
fn browser_pad(id: &str, is_standard: bool, report: &[u8]) -> (Arc<FakeDevice>, Gamepads) {
    // As Firefox has them.
    let is_firefox = id.starts_with("2dc8-");
    let agent = if is_firefox {
        "Windows Firefox/140.0"
    } else {
        "Windows"
    };
    let device = Arc::new(FakeDevice::default());
    device.set_feature(&[0, 3]);
    device.push(report);
    let system = Arc::new(FakeSystem::default());
    let info = browser::info("browser:0".to_owned(), id, is_standard, true, agent);
    system.plug(info, &device);
    (device, Gamepads::with_backend(Box::new(system)))
}

#[test]
fn browsers_have_a_standard() {
    let mut buttons = [(false, 0.0); 18];
    let id = "8BitDo Ultimate 2 (STANDARD GAMEPAD Vendor: 2dc8 Product: 6012)";
    let (device, mut gamepads) = browser_pad(id, true, &browser::encode(&buttons, &[0.0; 4]));
    let gamepad = gamepads.iter().next().unwrap();
    let guid = gamepad.guid().to_string();
    assert!(guid.starts_with("0300"), "{guid}");
    assert!(guid.ends_with("c82d00001260000000000085"));
    assert_eq!(gamepad.axis(Axis::LeftTrigger), 0);
    assert!(!gamepad.has_button(Button::LeftPaddle1));
    for index in [0, 8, 10, 12, 15, 16] {
        buttons[index] = (true, 1.0);
    }
    buttons[7] = (true, 0.5);
    device.push(&browser::encode(&buttons, &[1.0, -1.0, 0.0, 0.5]));
    gamepads.update_at(ms(1));
    let mut expected = [
        Button::South,
        Button::Back,
        Button::LeftStick,
        Button::Guide,
        Button::DpadUp,
        Button::DpadRight,
    ];
    let mut pressed = pressed(&gamepads);
    expected.sort_by_key(|&button| button as usize);
    pressed.sort_by_key(|&button| button as usize);
    assert_eq!(pressed, expected);
    let gamepad = gamepads.iter().next().unwrap();
    let axes = [Axis::LeftX, Axis::LeftY, Axis::RightX, Axis::RightY];
    let axes = axes.map(|axis| gamepad.axis(axis));
    assert_eq!(axes, [32767, -32767, 0, 16383]);
    assert_eq!(gamepad.axis(Axis::LeftTrigger), 0);
    assert!((16000..17000).contains(&gamepad.axis(Axis::RightTrigger)));

    let gamepad = gamepads.iter_mut().next().unwrap();
    gamepad.rumble(1, 2, ms(100)).unwrap();
    while device.written.lock().unwrap().is_empty() {
        std::thread::yield_now();
    }
    gamepad.rumble_triggers(3, 4, ms(100)).unwrap();
    drop(gamepads);
    let written = device.written.lock().unwrap();
    assert_eq!(written[0], [0, 1, 0, 2, 0, 0, 0, 0, 0]);
    assert_eq!(*written.last().unwrap(), [0; 9]);
}

#[test]
fn browsers_have_others_too() {
    let buttons = [(false, 0.0); 12];
    let mut axes = [0.0; 10];
    axes[9] = 9.0 / 7.0;
    let (device, mut gamepads) = browser_pad("Pad", false, &browser::encode(&buttons, &axes));
    let guid = gamepads.iter().next().unwrap().guid().to_string();
    assert!(guid.starts_with("0000"), "{guid}");
    assert!(guid.ends_with("506164000000000000000005"), "{guid}");
    axes[9] = -1.0;
    device.push(&browser::encode(&buttons, &axes));
    gamepads.update_at(ms(1));
    assert_eq!(pressed(&gamepads), [Button::DpadUp]);
    // A report of something else.
    device.push(&browser::encode(&[(true, 1.0); 3], &axes));
    gamepads.update_at(ms(2));
    assert_eq!(pressed(&gamepads), [Button::DpadUp]);
}

/// The numbers that an Ultimate 2 had in Chromium on Windows.
#[test]
fn browsers_only_number_an_ultimate_2() {
    let mut axes = [0.0; 10];
    (axes[3], axes[4], axes[9]) = (-1.0, -1.0, 9.0 / 7.0);
    let mut buttons = [(false, 0.0); 18];
    let id = "8BitDo Ultimate 2 Wireless Controller (Vendor: 2dc8 Product: 6012)";
    let (device, mut gamepads) = browser_pad(id, false, &browser::encode(&buttons, &axes));
    gamepads.update_at(ms(1));
    let gamepad = gamepads.iter().next().unwrap();
    for &axis in Axis::ALL {
        assert_eq!(gamepad.axis(axis), 0, "{axis:?}");
    }
    let numbers = [
        (0, Button::South),
        (1, Button::East),
        (2, Button::RightPaddle2),
        (3, Button::West),
        (4, Button::North),
        (5, Button::LeftPaddle2),
        (6, Button::LeftShoulder),
        (7, Button::RightShoulder),
        (10, Button::Back),
        (11, Button::Start),
        (12, Button::Guide),
        (13, Button::LeftStick),
        (14, Button::RightStick),
        (16, Button::LeftPaddle1),
        (17, Button::RightPaddle1),
    ];
    for (now, (number, button)) in (2..).zip(numbers) {
        buttons.fill((false, 0.0));
        buttons[number] = (true, 1.0);
        device.push(&browser::encode(&buttons, &axes));
        gamepads.update_at(ms(now * 1000));
        assert_eq!(pressed(&gamepads), [button], "{number}");
    }
    for (number, axis) in [
        (0, Axis::LeftX),
        (1, Axis::LeftY),
        (2, Axis::RightX),
        (5, Axis::RightY),
        (3, Axis::LeftTrigger),
        (4, Axis::RightTrigger),
    ] {
        let mut axes = axes;
        axes[number] = 1.0;
        device.push(&browser::encode(&buttons, &axes));
        gamepads.update_at(ms(60_000 + number as u64));
        let gamepad = gamepads.iter().next().unwrap();
        for &other in Axis::ALL {
            let expected = if other == axis { 32767 } else { 0 };
            assert_eq!(gamepad.axis(other), expected, "{number} {other:?}");
        }
    }
}

/// Firefox leaves the Ultimate 2's triggers out of the axes.
#[test]
fn firefox_has_only_buttons_for_an_ultimate_2s_triggers() {
    let mut buttons = [(false, 0.0); 18];
    let mut axes = [0.0; 10];
    axes[9] = 9.0 / 7.0;
    let id = "2dc8-6012-8BitDo Ultimate 2 Wireless Controller";
    let (device, mut gamepads) = browser_pad(id, false, &browser::encode(&buttons, &axes));
    gamepads.update_at(ms(1));
    let gamepad = gamepads.iter().next().unwrap();
    let guid = gamepad.guid().to_string();
    assert!(guid.ends_with("c82d00001260000000000005"), "{guid}");
    for &axis in Axis::ALL {
        assert_eq!(gamepad.axis(axis), 0, "{axis:?}");
    }
    buttons[8] = (true, 1.0);
    device.push(&browser::encode(&buttons, &axes));
    gamepads.update_at(ms(2));
    let gamepad = gamepads.iter().next().unwrap();
    assert_eq!(gamepad.axis(Axis::LeftTrigger), 32767);
    assert_eq!(gamepad.axis(Axis::RightTrigger), 0);
    buttons[8] = (false, 0.0);
    (buttons[9], buttons[17]) = ((true, 1.0), (true, 1.0));
    axes[5] = 1.0;
    device.push(&browser::encode(&buttons, &axes));
    gamepads.update_at(ms(3));
    assert_eq!(pressed(&gamepads), [Button::RightPaddle1]);
    let gamepad = gamepads.iter().next().unwrap();
    assert_eq!(gamepad.axis(Axis::LeftTrigger), 0);
    assert_eq!(gamepad.axis(Axis::RightTrigger), 32767);
    assert_eq!(gamepad.axis(Axis::RightY), 32767);
}

#[test]
fn a_guessed_mapping_can_be_replaced_by_the_players() {
    let id = "8BitDo Ultimate 2 Wireless Controller (Vendor: 2dc8 Product: 6012)";
    let parts = ([(false, 0.0); 18], [0.0; 10]);
    let (_, gamepads) = browser_pad(id, false, &browser::encode(&parts.0, &parts.1));
    assert!(!gamepads.iter().next().unwrap().is_mapping_a_guess());
    let (_, gamepads) = browser_pad("Pad", true, &browser::encode(&parts.0, &parts.1));
    assert!(!gamepads.iter().next().unwrap().is_mapping_a_guess());

    let name = "Pad (Vendor: 1234 Product: 5678)";
    let (device, mut gamepads) = browser_pad(name, false, &browser::encode(&parts.0, &parts.1));
    let gamepad = gamepads.iter().next().unwrap();
    assert!(gamepad.is_mapping_a_guess());
    let id = gamepad.id();
    let wanted = [
        SetupPart::Button(Button::South),
        SetupPart::Axis(Axis::RightY),
        SetupPart::Axis(Axis::LeftTrigger),
    ];
    let mut setup = MappingSetup::with_parts(gamepad, &wanted);
    let mut now = 0;
    let mut show = |gamepads: &mut Gamepads, setup: &mut MappingSetup, buttons: &[usize], axis| {
        let (mut all, mut axes) = parts;
        axes[6] = -1.0;
        for &button in buttons {
            all[button] = (true, 1.0);
        }
        if let Some((axis, value)) = axis {
            axes[axis] = value;
        }
        let mut answer = None;
        for _ in 0..40 {
            now += 10;
            device.push(&browser::encode(&all, &axes));
            gamepads.update_at(ms(now));
            let gamepad = gamepads.get(id).unwrap();
            answer = setup.update_at(gamepad.joystick(), ms(now)).or(answer);
        }
        answer
    };
    show(&mut gamepads, &mut setup, &[], None);
    for (part, (buttons, axis)) in wanted.into_iter().zip([
        (&[7][..], None),
        (&[], Some((5, -1.0))),
        (&[3], Some((6, 1.0))),
    ]) {
        assert_eq!(setup.part(), Some(part));
        assert_eq!(show(&mut gamepads, &mut setup, buttons, axis), None);
        let answer = show(&mut gamepads, &mut setup, &[], None);
        assert_eq!(answer, Some(SetupAnswer::Accepted(part)));
    }
    assert_eq!(setup.part(), None);
    let mapping = setup.mapping();
    assert!(
        mapping.contains(",a:b7,righty:a5,lefttrigger:a6,platform:"),
        "{mapping}"
    );
    events(&mut gamepads);
    assert!(gamepads.add_mapping(&mapping).unwrap());
    assert_eq!(events(&mut gamepads), [EventKind::Remapped]);
    show(&mut gamepads, &mut setup, &[7], Some((6, 1.0)));
    let gamepad = gamepads.get(id).unwrap();
    assert!(!gamepad.is_mapping_a_guess());
    assert_eq!(pressed(&gamepads), [Button::South]);
    assert_eq!(gamepad.axis(Axis::LeftTrigger), 32767);
    assert!(!gamepad.has_button(Button::East));
}
