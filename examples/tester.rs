//! Checks all parts of a controller: `cargo run --example tester`.
//!
//! It shows what is pressed, shakes the controller with the triggers, and ends
//! with a report when Back and Start (minus and plus) are held together. All it
//! says is in `controller-report.txt` too.

use std::fs::File;
use std::io::Write;
use std::sync::{Mutex, PoisonError};
use std::thread;
use std::time::Duration;

use sdl3_cc_rs::{Axis, Button, Error, EventKind, Finger, Gamepad, GamepadId, Gamepads, Sensor};

const REPORT_FILE: &str = "controller-report.txt";
/// What the light shows in turn.
const COLORS: [[u8; 3]; 4] = [[255, 0, 0], [0, 255, 0], [0, 0, 255], [0, 0, 0]];
static REPORT: Mutex<Option<File>> = Mutex::new(None);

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
    /// How often a finger has touched or left each touchpad.
    touches: Vec<u32>,
    /// The touchpads and numbers of the fingers that touch now.
    fingers: Vec<(usize, usize)>,
}

impl Seen {
    fn new(id: GamepadId) -> Self {
        Self {
            id,
            buttons: Vec::new(),
            axes: Axis::ALL.iter().map(|&axis| (axis, 0, 0)).collect(),
            sensor_events: 0,
            touches: Vec::new(),
            fingers: Vec::new(),
        }
    }
}

impl Seen {
    /// Shows when a finger comes and when it leaves, but not each move.
    fn touch(&mut self, touchpad: usize, finger: usize, state: Finger) {
        let place = (touchpad, finger);
        if self.fingers.contains(&place) == state.is_down {
            return;
        }
        if state.is_down {
            self.fingers.push(place);
        } else {
            self.fingers.retain(|&other| other != place);
        }
        if self.touches.len() <= touchpad {
            self.touches.resize(touchpad + 1, 0);
        }
        self.touches[touchpad] += 1;
        print_line(&format!("Touchpad {touchpad}, finger {finger}: {state:?}"));
    }
}

/// Prints a line above the one that shows the state, and into the file.
fn print_line(line: &str) {
    println!("\r{line:<100}");
    let mut file = REPORT.lock().unwrap_or_else(PoisonError::into_inner);
    if let Some(file) = &mut *file {
        let _ = writeln!(file, "{line}");
    }
}

fn main() {
    match File::create(REPORT_FILE) {
        Ok(file) => *REPORT.lock().unwrap_or_else(PoisonError::into_inner) = Some(file),
        Err(err) => println!("There will be no {REPORT_FILE}: {err}"),
    }
    print_line(&format!(
        "sdl3-cc-rs tester {} for {}",
        env!("CARGO_PKG_VERSION"),
        std::env::consts::OS
    ));
    if let Err(err) = run() {
        print_line(&format!("The test has failed: {err}"));
    }
    // Without this, a window that was opened for the tester closes at once.
    println!("\nPress Enter to close this. The report is in {REPORT_FILE}.");
    let _ = std::io::stdin().read_line(&mut String::new());
}

fn run() -> Result<(), Error> {
    if log::set_logger(&Logger).is_ok() {
        log::set_max_level(log::LevelFilter::Debug);
    }
    let mut gamepads = Gamepads::new()?;
    if gamepads.iter().next().is_none() {
        println!("No controller found yet. Connect one now.");
        println!("8BitDo controllers have more buttons and sensors in DInput mode than in");
        println!("Xbox mode: hold B and Home to turn on an Ultimate 2 that way.");
        println!("For a Steam Controller or a Steam Deck, close Steam first.");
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
                            if gamepad.has_sensor(sensor)
                                && let Err(err) = gamepad.set_sensor_enabled(sensor, true)
                            {
                                print_line(&format!("No {sensor:?}: {err}"));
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
                EventKind::Touch {
                    touchpad,
                    finger,
                    state,
                } => {
                    if let Some(seen) = &mut seen {
                        seen.touch(touchpad, finger, state);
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
            if tick.is_multiple_of(100) && gamepad.can_set_light() {
                let [red, green, blue] = COLORS[(tick / 100) as usize % COLORS.len()];
                gamepad.set_light(red, green, blue)?;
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
    print_line(&format!(
        "  vendor {:04x}, product {:04x}, version {:04x}, {:?}, {}",
        gamepad.vendor_id(),
        gamepad.product_id(),
        gamepad.product_version(),
        gamepad.bus(),
        gamepad.path()
    ));
    print_line(&format!("  mapping {}", gamepad.mapping()));
    print_line(&format!(
        "  rumble: {}, trigger rumble: {}, gyroscope: {}, accelerometer: {}, light: {}, touchpads: {}",
        yes_no(gamepad.can_rumble()),
        yes_no(gamepad.can_rumble_triggers()),
        yes_no(gamepad.has_sensor(Sensor::Gyroscope)),
        yes_no(gamepad.has_sensor(Sensor::Accelerometer)),
        yes_no(gamepad.can_set_light()),
        gamepad.touchpad_count(),
    ));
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
    for touchpad in 0..gamepad.touchpad_count() {
        for finger in gamepad.fingers(touchpad).iter().filter(|f| f.is_down) {
            line += &format!("  touch {touchpad} {:.2} {:.2}", finger.x, finger.y);
        }
    }
    print!("\r{line:<100}");
    let _ = std::io::stdout().flush();
}

fn report(gamepad: &Gamepad, seen: &Seen) {
    print_line("\n===== Report =====");
    describe(gamepad);
    print_line(&format!("  battery: {:?}", gamepad.battery()));
    let missing: Vec<_> = Button::ALL
        .iter()
        .filter(|&&button| gamepad.has_button(button) && !seen.buttons.contains(&button))
        .collect();
    print_line(&format!("  buttons that worked: {:?}", seen.buttons));
    print_line(&format!("  buttons not seen: {missing:?}"));
    for (axis, min, max) in &seen.axes {
        print_line(&format!("  {axis:?}: {min} to {max}"));
    }
    print_line(&format!("  sensor events: {}", seen.sensor_events));
    print_line(&format!("  touches of each touchpad: {:?}", seen.touches));
}
