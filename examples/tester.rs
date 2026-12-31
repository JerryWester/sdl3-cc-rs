//! Checks all parts of a controller: `cargo run --example tester`.
//!
//! It shows what is pressed, shakes the controller with the triggers, and ends
//! with a report when Back and Start (minus and plus) are held together.

use std::io::Write;
use std::thread;
use std::time::Duration;

use sdl3_cc_rs::{Axis, Button, Error, EventKind, Gamepad, GamepadId, Gamepads, Sensor};

/// Prints the crate's messages, which tell why a controller is not found.
struct Logger;

impl log::Log for Logger {
    fn enabled(&self, _: &log::Metadata) -> bool {
        true
    }

    fn log(&self, record: &log::Record) {
        print_line(&format!("[{}] {}", record.level(), record.args()));
    }

    fn flush(&self) {}
}

/// What the tested controller has shown so far.
struct Seen {
    id: GamepadId,
    buttons: Vec<Button>,
    /// The lowest and highest value of each axis.
    axes: Vec<(Axis, i16, i16)>,
    sensor_events: u32,
}

impl Seen {
    fn new(id: GamepadId) -> Self {
        Self {
            id,
            buttons: Vec::new(),
            axes: Axis::ALL.iter().map(|&axis| (axis, 0, 0)).collect(),
            sensor_events: 0,
        }
    }
}

/// Prints a line above the one that shows the state.
fn print_line(line: &str) {
    println!("\r{line:<100}");
}

fn main() -> Result<(), Error> {
    if log::set_logger(&Logger).is_ok() {
        log::set_max_level(log::LevelFilter::Debug);
    }
    let mut gamepads = Gamepads::new()?;
    if gamepads.iter().next().is_none() {
        println!("No controller found yet. Connect one now.");
        println!("8BitDo controllers have more buttons and sensors in DInput mode than in");
        println!("Xbox mode: hold B and Home to turn on an Ultimate 2 that way.");
    }

    let mut seen: Option<Seen> = None;
    for tick in 0u32.. {
        gamepads.update();
        while let Some(event) = gamepads.next_event() {
            let is_tested = seen.as_ref().is_some_and(|seen| seen.id == event.gamepad);
            match event.kind {
                EventKind::Added => {
                    let Some(gamepad) = gamepads.get_mut(event.gamepad) else {
                        continue;
                    };
                    describe(gamepad);
                    let has_mapping = gamepad.has_mapping();
                    if seen.is_none() {
                        for sensor in [Sensor::Gyroscope, Sensor::Accelerometer] {
                            if gamepad.has_sensor(sensor) {
                                gamepad.set_sensor_enabled(sensor, true)?;
                            }
                        }
                        println!(
                            "Press every button, move both sticks all the way around, and pull"
                        );
                        println!(
                            "the triggers, which rumble. Hold Back and Start (- and +) to end.\n"
                        );
                        seen = Some(Seen::new(event.gamepad));
                        if !has_mapping {
                            println!(
                                "This controller has no mapping, so only its numbers are shown."
                            );
                            println!("Press Ctrl and C to end.\n");
                            gamepads.set_raw_events(true);
                        }
                    }
                }
                EventKind::Removed => {
                    print_line(&format!("Controller {} is gone.", event.gamepad));
                    if is_tested {
                        seen = None;
                    }
                }
                _ if !is_tested => {}
                EventKind::Button { button, pressed } => {
                    let action = if pressed { "pressed" } else { "released" };
                    print_line(&format!("{button:?} {action}"));
                    if let Some(seen) = &mut seen
                        && !seen.buttons.contains(&button)
                    {
                        seen.buttons.push(button);
                    }
                }
                EventKind::Axis { axis, value } => {
                    let axes = seen.iter_mut().flat_map(|seen| &mut seen.axes);
                    for (_, min, max) in axes.filter(|(a, ..)| *a == axis) {
                        *min = value.min(*min);
                        *max = value.max(*max);
                    }
                }
                EventKind::RawAxis { .. } => {}
                EventKind::Sensor { .. } => {
                    if let Some(seen) = &mut seen {
                        seen.sensor_events += 1;
                    }
                }
                other => print_line(&format!("{other:?}")),
            }
        }

        if let Some(seen) = &seen
            && let Some(gamepad) = gamepads.get_mut(seen.id)
        {
            if gamepad.can_rumble() {
                let strength = |axis| gamepad.axis(axis).max(0) as u16 * 2;
                let (low, high) = (strength(Axis::LeftTrigger), strength(Axis::RightTrigger));
                gamepad.rumble(low, high, Duration::from_secs(1))?;
            }
            if tick.is_multiple_of(10) {
                show_state(gamepad);
            }
            if gamepad.is_pressed(Button::Back) && gamepad.is_pressed(Button::Start) {
                report(gamepad, seen);
                return Ok(());
            }
        }
        thread::sleep(Duration::from_millis(8));
    }
    Ok(())
}

fn describe(gamepad: &Gamepad) {
    print_line(&format!(
        "\nController {}: {}",
        gamepad.id(),
        gamepad.name()
    ));
    println!(
        "  vendor {:04x}, product {:04x}, version {:04x}, {:?}",
        gamepad.vendor_id(),
        gamepad.product_id(),
        gamepad.product_version(),
        gamepad.bus()
    );
    println!("  mapping {}", gamepad.mapping());
    println!(
        "  rumble: {}, trigger rumble: {}, gyroscope: {}, accelerometer: {}",
        yes_no(gamepad.can_rumble()),
        yes_no(gamepad.can_rumble_triggers()),
        yes_no(gamepad.has_sensor(Sensor::Gyroscope)),
        yes_no(gamepad.has_sensor(Sensor::Accelerometer)),
    );
}

fn yes_no(value: bool) -> &'static str {
    if value { "yes" } else { "no" }
}

fn show_state(gamepad: &Gamepad) {
    let axis = |axis| gamepad.axis_f32(axis);
    let mut line = format!(
        "left {:+.2} {:+.2}  right {:+.2} {:+.2}  triggers {:.2} {:.2}",
        axis(Axis::LeftX),
        axis(Axis::LeftY),
        axis(Axis::RightX),
        axis(Axis::RightY),
        axis(Axis::LeftTrigger),
        axis(Axis::RightTrigger),
    );
    if let Some([x, y, z]) = gamepad.sensor(Sensor::Gyroscope) {
        line += &format!("  gyro {x:+.1} {y:+.1} {z:+.1}");
    }
    if let Some([x, y, z]) = gamepad.sensor(Sensor::Accelerometer) {
        line += &format!("  accel {x:+.1} {y:+.1} {z:+.1}");
    }
    print!("\r{line:<100}");
    let _ = std::io::stdout().flush();
}

fn report(gamepad: &Gamepad, seen: &Seen) {
    print_line("\n===== Report =====");
    describe(gamepad);
    println!("  battery: {:?}", gamepad.battery());
    let missing: Vec<_> = Button::ALL
        .iter()
        .filter(|&&button| gamepad.has_button(button) && !seen.buttons.contains(&button))
        .collect();
    println!("  buttons that worked: {:?}", seen.buttons);
    println!("  buttons not seen: {missing:?}");
    for (axis, min, max) in &seen.axes {
        println!("  {axis:?}: {min} to {max}");
    }
    println!("  sensor events: {}", seen.sensor_events);
}
