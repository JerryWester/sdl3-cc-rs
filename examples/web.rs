//! Shows all controllers on a web page, `examples/web.html`. Its first lines
//! tell how to build it.

#![cfg(all(target_arch = "wasm32", target_os = "unknown"))]

use std::fmt::Write;
use std::time::Duration;

use sdl3_cc_rs::{
    Axis, Button, EventKind, GamepadId, Gamepads, MappingSetup, SetupAnswer, SetupPart,
};
use wasm_bindgen::prelude::*;

/// Where the button is, if it is one of the four main ones.
fn picture(part: SetupPart) -> String {
    let faces = [Button::North, Button::West, Button::East, Button::South];
    let faces = faces.map(SetupPart::Button);
    if !faces.contains(&part) {
        return String::new();
    }
    let [north, west, east, south] = faces.map(|face| if face == part { '●' } else { '○' });
    format!("\n    {north}\n  {west}   {east}\n    {south}\n\n")
}

/// What the page has.
#[wasm_bindgen]
pub struct Tester {
    gamepads: Gamepads,
    /// The controller that was used last.
    last: Option<GamepadId>,
    setup: Option<MappingSetup>,
    /// What is wrong with the last input of the setup.
    note: String,
}

#[wasm_bindgen]
impl Tester {
    /// Fails if this isn't a browser that can read controllers.
    #[wasm_bindgen(constructor)]
    pub fn new() -> Result<Tester, JsError> {
        let mut gamepads = Gamepads::new()?;
        // For controllers whose mapping is wrong.
        gamepads.set_raw_events(true);
        Ok(Self {
            gamepads,
            last: None,
            setup: None,
            note: String::new(),
        })
    }

    /// Reads the controllers, and shakes those whose triggers are pulled.
    /// Returns a line for each thing that has happened.
    pub fn update(&mut self) -> String {
        self.gamepads.update();
        let mut lines = String::new();
        while let Some(event) = self.gamepads.next_event() {
            let id = event.gamepad;
            if matches!(
                event.kind,
                EventKind::Added | EventKind::RawButton { pressed: true, .. }
            ) {
                self.last = Some(id);
            }
            let _ = match event.kind {
                EventKind::Button { button, pressed } => {
                    let action = if pressed { "pressed" } else { "released" };
                    writeln!(lines, "{id}: {button:?} {action}")
                }
                EventKind::Added => match self.gamepads.get(id) {
                    Some(gamepad) => writeln!(
                        lines,
                        "{id}: found {}, {:?}, {:04x}:{:04x}, rumble: {}, in the triggers: {}\n\
                         {id}: {}{}",
                        gamepad.name(),
                        gamepad.kind(),
                        gamepad.vendor_id(),
                        gamepad.product_id(),
                        gamepad.can_rumble(),
                        gamepad.can_rumble_triggers(),
                        gamepad.mapping(),
                        if gamepad.is_mapping_a_guess() {
                            "\nThis mapping is a guess."
                        } else {
                            ""
                        },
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
        self.update_setup();
        for gamepad in self.gamepads.iter_mut() {
            let [low, high] = [Axis::LeftTrigger, Axis::RightTrigger]
                .map(|axis| u16::try_from(gamepad.axis(axis)).unwrap_or(0) * 2);
            // Not all can.
            let _ = gamepad.rumble(low, high, Duration::from_secs(1));
        }
        lines
    }

    fn update_setup(&mut self) {
        let Some(setup) = &mut self.setup else {
            return;
        };
        let Some(gamepad) = self.gamepads.get(setup.gamepad()) else {
            self.setup = None;
            return;
        };
        self.note = match setup.update(gamepad) {
            None => return,
            Some(SetupAnswer::Accepted(_)) => String::new(),
            Some(SetupAnswer::AlreadyUsed(SetupPart::Button(part))) => {
                format!("That was {part:?} already. Skip this one if it isn't there.")
            }
            Some(SetupAnswer::AlreadyUsed(SetupPart::Axis(part))) => {
                format!("That was {part:?} already. Skip this one if it isn't there.")
            }
            Some(SetupAnswer::NotAStick) => "That was no stick.".to_owned(),
        };
    }

    /// Begins to ask for the parts of the controller that was used last. Returns
    /// whether there is one.
    pub fn start_setup(&mut self) -> bool {
        self.note.clear();
        let gamepad = self.last.and_then(|id| self.gamepads.get(id));
        let gamepad = gamepad.or(self.gamepads.iter().next());
        self.setup = gamepad.map(MappingSetup::new);
        self.setup.is_some()
    }

    /// What the player should do now. Nothing if no setup is running.
    pub fn prompt(&self) -> Option<String> {
        let setup = self.setup.as_ref()?;
        let gamepad = self.gamepads.get(setup.gamepad())?;
        let (done, count) = setup.progress();
        let Some(part) = setup.part() else {
            return Some("That was all.".to_owned());
        };
        let (name, number) = (gamepad.name(), done + 1);
        let release = if setup.is_waiting_for_release() {
            "Now let go of everything."
        } else {
            self.note.as_str()
        };
        let picture = picture(part);
        Some(format!(
            "{name}, {number} of {count}\n{}.\n{picture}{release}",
            part.prompt()
        ))
    }

    /// Whether the setup has asked for everything.
    pub fn is_setup_done(&self) -> bool {
        self.setup
            .as_ref()
            .is_some_and(|setup| setup.part().is_none())
    }

    /// Goes on without the current part.
    pub fn skip(&mut self) {
        self.note.clear();
        if let Some(setup) = &mut self.setup {
            setup.skip();
        }
    }

    /// Asks for the last part again.
    pub fn back(&mut self) {
        self.note.clear();
        if let Some(setup) = &mut self.setup {
            setup.back();
        }
    }

    /// Ends the setup without a result.
    pub fn cancel_setup(&mut self) {
        self.setup = None;
    }

    /// Ends the setup, uses what it has found out and returns it.
    pub fn finish_setup(&mut self) -> Result<Option<String>, JsError> {
        let Some(setup) = self.setup.take() else {
            return Ok(None);
        };
        let mapping = setup.mapping();
        self.gamepads.add_mapping(&mapping)?;
        Ok(Some(mapping))
    }

    /// Uses a mapping from an earlier visit.
    pub fn add_mapping(&mut self, mapping: &str) -> Result<(), JsError> {
        self.gamepads.add_mapping(mapping)?;
        Ok(())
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
