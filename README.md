# sdl3-cc-rs

SDL3's game controller code, ported to native Rust. Building it needs no C or
C++ toolchain, and nothing of SDL or HIDAPI is linked.

This is an altered version of parts of [SDL](https://www.libsdl.org) 3.4.22. It
is not the original, and SDL's authors have nothing to do with it.

> [!WARNING]
> Most controllers are untested. Use this at your own risk.

## AI usage

The code, tests and documentation in this repository are written by an AI,
Anthropic's Claude, which translates them from the source code of SDL and HIDAPI.
The repository's owner sets the goals, tries it with real controllers and decides
what is merged. Most of it has only been tested with simulated controllers, as
the tables below show.

## What works

| | State |
| --- | --- |
| Windows | All controllers. Those without a driver of their own (see below) have only what Windows offers |
| Linux | All controllers, as on Windows. Not tried on a real system yet |
| macOS | Most controllers, see below. Not tried on a real system yet |
| Browsers | All controllers that the browser knows. Tried on Windows in Chromium and Firefox |
| SDL's other drivers, such as those for the Switch 2, the Wii and Nintendo's own GameCube adapter | Planned |

| Controller | Tested with a real one |
| --- | --- |
| 8BitDo Ultimate 2 | Yes, on Windows over Bluetooth, also in Firefox |
| Xbox controllers (XInput) | Yes, with an 8BitDo Ultimate 2 in Xbox mode |
| Steam Controllers of 2015 and 2026 | No |
| PS4 and PS5 controllers, those of other companies too | No |
| PS3 controllers of other companies, and on macOS Sony's own | No |
| Xbox controllers over Bluetooth on macOS | No |
| The Steam Deck's built-in controls | No |
| Amazon Luna, Google Stadia, NVIDIA SHIELD and Hori's HORIPAD for Steam | No |
| Flydigi's Apex and Vader controllers | No |
| Controllers with the SInput protocol, such as the ProGCC | No |
| ZUIKI's MASCON PRO and EVOTOP | No |
| GameCube controllers at an adapter in PC mode | No |
| Switch controllers, Joy-Cons, and Nintendo's NES, SNES, N64 and Genesis controllers | No |
| Other controllers (DirectInput on Windows, evdev on Linux, IOKit on macOS) | No |
| 8BitDo Ultimate 2C, Ultimate 3, Pro 2, Pro 3, SF30 Pro, SN30 Pro | No |

Buttons (those on the back too), sticks, triggers, rumble, gyroscope,
accelerometer, touchpads, battery, light and hotplug are there, as far as the
controller has them. `Gamepad::send_effect` sends a controller what only its kind
understands, such as the state of a DualSense's triggers. The 8BitDo controllers'
lights can't be set, as in SDL.

An **8BitDo Ultimate 2** has all its parts only in DInput mode or over
Bluetooth. For DInput mode, hold B and Home while turning it on. In Xbox mode
Windows takes it for an Xbox controller, which has no back buttons and no motion
sensors. Outside of Xbox mode, rumble, motion sensors and battery need the
controller's firmware 1.03 or newer.

**Xbox controllers** are limited by XInput on Windows: at most four at a time, no rumble in
the triggers, and no Share button or paddles. SDL has the same limits unless it
is told to use another way.

**Steam Controllers** work with a cable, over Bluetooth and through their
dongles. The right touchpad of the one of 2015 is the right stick, and it can't
rumble, as in SDL. Both touchpads of the one of 2026 tell where a finger is.
Close Steam to use them, or start the program from Steam.

**PS4 and PS5 controllers** work with a cable and over Bluetooth. The light shows
which player it is, until the program sets a color. Over Bluetooth, the
controller is told to send its motion sensors too. Until it is turned off, other
programs that don't know this can't read it.

**Switch controllers** work with a cable and over Bluetooth. A left and a right
Joy-Con are one gamepad together, and a single one is a small gamepad, held
sideways. `Gamepads::set_joycon_pairs` turns pairs off. Over Bluetooth, the
battery is only known once a program has turned on a motion sensor, except for
Joy-Cons.

**Flydigi's Apex 5, Apex 6 and Vader 5 Pro** need "Allow third-party apps to take
over mappings" in Flydigi's Space Station, if that is running.

**Other controllers** are read with DirectInput on Windows, which has no motion
sensors and no battery. SDL's 310 mappings tell what their buttons are. A controller that
isn't in that list only has numbers (`Gamepad::has_mapping`) until the program
adds a mapping, for example from
[SDL_GameControllerDB](https://github.com/mdqinc/SDL_GameControllerDB).

**On Linux**, controllers with a driver of their own are read through
`/dev/hidraw*`. Many systems let only root open these files unless there is a
udev rule for the controller, such as those that come with Steam (often in a
package called `steam-devices`). Without one, the controller is read with evdev
as all others are, which lacks some of its parts. evdev has motion sensors if the
kernel's driver does, and no battery, and SDL's 283 mappings for Linux tell what
the buttons are. For a gamepad that isn't in that list, the kernel's names for
them do. Neither libudev nor any other library is needed.

**On macOS**, Xbox controllers only work over Bluetooth. With a cable, macOS has
them only in its GameController framework, which this doesn't use yet. Controllers
without a driver of their own can't rumble there, and neither can the SHIELD and
the Luna. SDL's 150 mappings for macOS tell what the buttons are.

**In browsers** (`wasm32-unknown-unknown` with wasm-bindgen), the browser's Gamepad
API reads all controllers. It has no motion sensors and no battery, and rumble only where the
browser can do it. A controller shows up once one of its buttons has been pressed while the page is open. Many
controllers are only numbers to the browser, such as an 8BitDo Ultimate 2 outside
of Xbox mode, whose buttons on the back work then. On Windows, SDL's mappings for
DirectInput tell what these numbers are. Elsewhere, or for a controller that isn't
among them, SDL's mapping for browsers can have them wrong. Firefox on Windows
doesn't tell how far the Ultimate 2's triggers are pulled, only whether they are.

Under Steam, controllers that Steam Input takes care of are left to it, as in
SDL.

## Using it

```rust
let mut gamepads = sdl3_cc_rs::Gamepads::new()?;
loop {
    gamepads.update(); // once per frame
    while let Some(event) = gamepads.next_event() {
        println!("{event:?}");
    }
    for gamepad in gamepads.iter() {
        let x = gamepad.axis_f32(sdl3_cc_rs::Axis::LeftX);
        let jumps = gamepad.is_pressed(sdl3_cc_rs::Button::South);
    }
}
```

`cargo doc --open` has the rest.

## Controllers with wrong or missing buttons

`MappingSetup` asks the player for one part after the other, such as "Press up
on the D-pad", and makes a mapping of the answers. The program shows the prompts
and saves the mapping. `Gamepad::is_mapping_a_guess` and `Gamepad::has_mapping` tell
when to offer that. `examples/web.html` shows how it can look.

## Testing a controller

```
cargo run --example tester
```

It shows what is pressed, rumbles with the triggers and changes the light's color. Hold Back and Start
(`-` and `+`) to end it with a report, which is in `controller-report.txt` too.

For browsers, `examples/web.html` is a page that does the same. Its first lines tell
how to build it.

## How it differs from SDL

- All known controllers are opened when they are found. SDL leaves that to the
  program.
- The program tells whether it has the focus, with `Gamepads::set_input_enabled`.
- Devices coming and going are noticed without a window or a message loop.
- Most of SDL's hints are missing. Those in mappings and those that Steam sets
  are read from the environment.
- On Linux, what udev tells is read from files, so that libudev isn't needed.
- Joysticks and wheels are in the same list as gamepads.

## License

zlib, as SDL. The HID code for Windows, Linux and macOS comes from HIDAPI and is under its BSD-style
license. See [LICENSE](LICENSE) and [licenses](licenses).
