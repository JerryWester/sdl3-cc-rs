//! Controllers in a browser, from its Gamepad API.
//!
//! Browsers tell about a controller once one of its buttons has been pressed
//! while the page is shown.

use std::cell::RefCell;
use std::io;
use std::sync::Arc;
use std::time::Duration;

use js_sys::{Array, Function, Object, Promise, Reflect};
use wasm_bindgen::prelude::*;

use super::{HidBackend, HidDevice, HidInfo};
use crate::drivers::browser::{
    CAN_RUMBLE, CAN_RUMBLE_TRIGGERS, FEATURE_ABILITIES, decode_rumble, encode, info,
};

const PREFIX: &str = "browser:";
/// Longer than the time after which rumble is sent again, in milliseconds.
const RUMBLE_DURATION: u32 = 3000;

// `web-sys` has most of this, but not `playEffect`.
#[wasm_bindgen]
extern "C" {
    type Navigator;
    #[wasm_bindgen(method, structural, catch, js_name = getGamepads)]
    fn gamepads(this: &Navigator) -> Result<JsValue, JsValue>;
    #[wasm_bindgen(method, structural, getter, js_name = userAgent)]
    fn user_agent(this: &Navigator) -> Option<String>;

    type JsGamepad;
    #[wasm_bindgen(method, structural, getter)]
    fn id(this: &JsGamepad) -> String;
    #[wasm_bindgen(method, structural, getter)]
    fn index(this: &JsGamepad) -> u32;
    #[wasm_bindgen(method, structural, getter)]
    fn connected(this: &JsGamepad) -> bool;
    #[wasm_bindgen(method, structural, getter)]
    fn mapping(this: &JsGamepad) -> String;
    #[wasm_bindgen(method, structural, getter)]
    fn buttons(this: &JsGamepad) -> Array;
    #[wasm_bindgen(method, structural, getter)]
    fn axes(this: &JsGamepad) -> Array;
    #[wasm_bindgen(method, structural, getter, js_name = vibrationActuator)]
    fn actuator(this: &JsGamepad) -> Option<Actuator>;

    type JsButton;
    #[wasm_bindgen(method, structural, getter)]
    fn pressed(this: &JsButton) -> bool;
    #[wasm_bindgen(method, structural, getter)]
    fn value(this: &JsButton) -> f64;

    type Actuator;
    #[wasm_bindgen(method, structural, getter)]
    fn effects(this: &Actuator) -> JsValue;
    #[wasm_bindgen(method, structural, getter, js_name = playEffect)]
    fn play_function(this: &Actuator) -> JsValue;
    #[wasm_bindgen(method, structural, catch, js_name = playEffect)]
    fn play(this: &Actuator, kind: &str, options: &JsValue) -> Result<JsValue, JsValue>;
}

fn error(value: JsValue) -> io::Error {
    io::Error::other(format!("{value:?}"))
}

fn navigator() -> io::Result<Navigator> {
    let navigator = Reflect::get(&js_sys::global(), &"navigator".into()).map_err(error)?;
    if navigator.is_undefined() || navigator.is_null() {
        return Err(io::ErrorKind::Unsupported.into());
    }
    Ok(navigator.unchecked_into())
}

/// The connected ones. The browser has a copy of the state at this time.
fn gamepads() -> io::Result<Vec<JsGamepad>> {
    let gamepads = navigator()?.gamepads().map_err(error)?;
    let gamepads = Array::from(&gamepads);
    // Some are null.
    let gamepads = gamepads.iter().filter(JsValue::is_object);
    let gamepads = gamepads.map(JsCast::unchecked_into::<JsGamepad>);
    Ok(gamepads.filter(JsGamepad::connected).collect())
}

/// Another controller can have the same place later, so the name is part of it.
fn path(gamepad: &JsGamepad) -> String {
    format!("{PREFIX}{}:{}", gamepad.index(), gamepad.id())
}

impl Actuator {
    fn abilities(&self) -> u8 {
        if !self.play_function().is_function() {
            return 0;
        }
        // Safari doesn't have the list.
        let effects = self.effects();
        let has_triggers = Array::is_array(&effects)
            && Array::from(&effects).includes(&"trigger-rumble".into(), 0);
        CAN_RUMBLE | if has_triggers { CAN_RUMBLE_TRIGGERS } else { 0 }
    }
}

fn abilities(gamepad: &JsGamepad) -> u8 {
    gamepad
        .actuator()
        .map_or(0, |actuator| actuator.abilities())
}

pub(super) struct BrowserHid {
    /// How often the controllers have changed, and those of the last time.
    changes: RefCell<(u32, Vec<String>)>,
}

impl BrowserHid {
    /// Fails if this isn't a browser's main thread, or an old browser.
    pub fn new() -> io::Result<Self> {
        let navigator = navigator()?;
        let function = Reflect::get(&navigator, &"getGamepads".into()).map_err(error)?;
        if !function.is_function() {
            return Err(io::ErrorKind::Unsupported.into());
        }
        if let Err(err) = gamepads() {
            log::warn!("the page may not use gamepads: {err}");
        }
        Ok(Self {
            changes: RefCell::default(),
        })
    }
}

impl HidBackend for BrowserHid {
    fn enumerate(&self) -> io::Result<Vec<HidInfo>> {
        let user_agent = navigator()?.user_agent().unwrap_or_default();
        let gamepads = gamepads()?;
        let infos = gamepads.iter().map(|gamepad| {
            info(
                path(gamepad),
                &gamepad.id(),
                gamepad.mapping() == "standard",
                abilities(gamepad) & CAN_RUMBLE_TRIGGERS != 0,
                &user_agent,
            )
        });
        Ok(infos.collect())
    }

    fn open(&self, path: &str) -> io::Result<Arc<dyn HidDevice>> {
        let device = BrowserDevice {
            path: path.to_owned(),
        };
        device.find()?;
        Ok(Arc::new(device))
    }

    fn change_count(&self) -> u32 {
        let paths = gamepads().unwrap_or_default().iter().map(path).collect();
        let mut changes = self.changes.borrow_mut();
        if changes.1 != paths {
            changes.0 = changes.0.wrapping_add(1);
            changes.1 = paths;
        }
        changes.0
    }
}

/// This has no object of the browser, because those can't go to other threads.
struct BrowserDevice {
    path: String,
}

impl BrowserDevice {
    fn find(&self) -> io::Result<JsGamepad> {
        let gamepad = gamepads()?.into_iter().find(|one| path(one) == self.path);
        gamepad.ok_or(io::ErrorKind::BrokenPipe.into())
    }
}

impl HidDevice for BrowserDevice {
    /// Always has a report.
    fn read(&self, data: &mut [u8], _: Duration) -> io::Result<usize> {
        let gamepad = self.find()?;
        let (buttons, axes) = (gamepad.buttons(), gamepad.axes());
        let buttons = buttons.iter().map(|button| {
            let button: JsButton = button.unchecked_into();
            (button.pressed(), button.value() as f32)
        });
        let axes = axes
            .iter()
            .map(|value| value.as_f64().unwrap_or(0.0) as f32);
        let report = encode(&buttons.collect::<Vec<_>>(), &axes.collect::<Vec<_>>());
        let data = data.get_mut(..report.len());
        data.ok_or(io::ErrorKind::InvalidInput)?
            .copy_from_slice(&report);
        Ok(report.len())
    }

    /// `Emscripten_UpdateRumble`.
    fn write(&self, data: &[u8]) -> io::Result<()> {
        let strengths = decode_rumble(data).ok_or(io::ErrorKind::InvalidInput)?;
        let [low, high, left, right] = strengths;
        let actuator = self.find()?.actuator();
        let actuator = actuator.ok_or(io::ErrorKind::Unsupported)?;
        let options = Object::new();
        for (name, value) in [
            ("startDelay", 0.0),
            ("duration", RUMBLE_DURATION.into()),
            ("strongMagnitude", low),
            ("weakMagnitude", high),
            ("leftTrigger", left),
            ("rightTrigger", right),
        ] {
            Reflect::set(&options, &name.into(), &value.into()).map_err(error)?;
        }
        // The standard has the triggers only in the second kind, which not all
        // controllers can do.
        let kind = if left == 0.0 && right == 0.0 {
            "dual-rumble"
        } else {
            "trigger-rumble"
        };
        let result = actuator.play(kind, &options).map_err(error)?;
        // It fails if the controller is unplugged, for example. Nobody has to
        // know.
        if let Ok(promise) = result.dyn_into::<Promise>() {
            let ignore: Function = Closure::once_into_js(|_: JsValue| {}).unchecked_into();
            let then = Reflect::get(&promise, &"catch".into()).map_err(error)?;
            let then: Function = then.dyn_into().map_err(error)?;
            then.call1(&promise, &ignore).map_err(error)?;
        }
        Ok(())
    }

    fn feature_report(&self, data: &mut [u8]) -> io::Result<usize> {
        match data {
            [FEATURE_ABILITIES, value, ..] => {
                *value = abilities(&self.find()?);
                Ok(2)
            }
            _ => Err(io::ErrorKind::InvalidInput.into()),
        }
    }
}
