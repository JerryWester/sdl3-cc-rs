//! Shows all controllers on a web page, `examples/web.html`. Its first lines
//! tell how to build it.

#![cfg(all(target_arch = "wasm32", target_os = "unknown"))]

use std::fmt::Write;
use std::time::Duration;

use sdl3_cc_rs::{Axis, Button, EventKind, Gamepads};
use wasm_bindgen::prelude::*;

/// What the page has.
#[wasm_bindgen]
pub struct Tester {
    gamepads: Gamepads,
}

#[wasm_bindgen]
impl Tester {
    /// Fails if this isn't a browser that can read controllers.
    #[wasm_bindgen(constructor)]
    pub fn new() -> Result<Tester, JsError> {
        let mut gamepads = Gamepads::new()?;
        // For controllers whose mapping is wrong.
        gamepads.set_raw_events(true);
        Ok(Self { gamepads })
    }

    /// Reads the controllers, and shakes those whose triggers are pulled.
    /// Returns a line for each thing that has happened.
    pub fn update(&mut self) -> String {
        self.gamepads.update();
        let mut lines = String::new();
        while let Some(event) = self.gamepads.next_event() {
            let id = event.gamepad;
            let _ = match event.kind {
                EventKind::Button { button, pressed } => {
                    let action = if pressed { "pressed" } else { "released" };
                    writeln!(lines, "{id}: {button:?} {action}")
                }
                EventKind::Added => match self.gamepads.get(id) {
                    Some(gamepad) => writeln!(
                        lines,
                        "{id}: found {}, {:?}, {:04x}:{:04x}, rumble: {}, in the triggers: {}\n\
                         {id}: {}",
                        gamepad.name(),
                        gamepad.kind(),
                        gamepad.vendor_id(),
                        gamepad.product_id(),
                        gamepad.can_rumble(),
                        gamepad.can_rumble_triggers(),
                        gamepad.mapping(),
                    ),
                    None => Ok(()),
                },
                EventKind::RawButton { button, pressed } => {
                    let action = if pressed { "down" } else { "up" };
                    writeln!(lines, "{id}:     number {button} {action}")
                }
                EventKind::Axis { .. } | EventKind::RawAxis { .. } | EventKind::RawHat { .. } => {
                    Ok(())
                }
                other => writeln!(lines, "{id}: {other:?}"),
            };
        }
        for gamepad in self.gamepads.iter_mut() {
            let [low, high] = [Axis::LeftTrigger, Axis::RightTrigger]
                .map(|axis| u16::try_from(gamepad.axis(axis)).unwrap_or(0) * 2);
            // Not all can.
            let _ = gamepad.rumble(low, high, Duration::from_secs(1));
        }
        lines
    }

    /// What is pressed now, with a line for each controller.
    pub fn state(&self) -> String {
        let mut text = String::new();
        for gamepad in self.gamepads.iter() {
            let _ = write!(text, "{}: {}", gamepad.id(), gamepad.name());
            for &axis in Axis::ALL {
                let _ = write!(text, "  {axis:?} {:+.2}", gamepad.axis_f32(axis));
            }
            for &button in Button::ALL {
                if gamepad.is_pressed(button) {
                    let _ = write!(text, "  {button:?}");
                }
            }
            text.push_str("\n  Numbered axes:");
            for (number, value) in gamepad.joystick().axes().enumerate() {
                let _ = write!(text, "  {number}: {:+.2}", f32::from(value) / 32767.0);
            }
            text.push('\n');
        }
        text
    }
}
