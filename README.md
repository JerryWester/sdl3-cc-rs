# sdl3-cc-rs

SDL3's game controller code, ported to native Rust. Building it needs no C or
C++ toolchain, and nothing of SDL or HIDAPI is linked.

This is an altered version of parts of [SDL](https://www.libsdl.org) 3.4.22. It
is not the original, and SDL's authors have nothing to do with it.

> [!WARNING]
> Most controllers are untested. Use this at your own risk.

## What works

| | State |
| --- | --- |
| Windows | Xbox controllers and those that behave like one, and the 8BitDo controllers in the table below |
| Linux, browsers | Planned, `Gamepads::new` returns an error |
| Other controllers, such as those for PlayStation and Switch | Planned |

| Controller | Tested with a real one |
| --- | --- |
| 8BitDo Ultimate 2 | Yes, on Windows over Bluetooth (Home button not checked) |
| Xbox controllers (XInput) | Partly, with an 8BitDo Ultimate 2 in Xbox mode: sticks, triggers, Back and Start |
| 8BitDo Ultimate 2C, Ultimate 3, Pro 2, Pro 3, SF30 Pro, SN30 Pro | No |

Buttons (those on the back too), sticks, triggers, rumble, gyroscope,
accelerometer, battery and hotplug are there, as far as the controller has them.

An **8BitDo Ultimate 2** has all its parts only in DInput mode or over
Bluetooth. For DInput mode, hold B and Home while turning it on. In Xbox mode
Windows takes it for an Xbox controller, which has no back buttons and no motion
sensors. Outside of Xbox mode, rumble, motion sensors and battery need the
controller's firmware 1.03 or newer.

**Xbox controllers** are limited by XInput: at most four at a time, no rumble in
the triggers, and no Share button or paddles. SDL has the same limits unless it
is told to use another way.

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

## Testing a controller

```
cargo run --example tester
```

It shows what is pressed and rumbles with the triggers. Hold Back and Start
(`-` and `+`) to end it with a report.

## How it differs from SDL

- All known controllers are opened when they are found. SDL leaves that to the
  program.
- The program tells whether it has the focus, with `Gamepads::set_input_enabled`.
- Devices coming and going are noticed without a window or a message loop.
- SDL's hints are missing, except in mappings, where they are read from the
  environment.
- SDL's table of mappings for generic controllers is missing until there is a
  driver for these.

## License

zlib, as SDL. The Windows HID code comes from HIDAPI and is under its BSD-style
license. See [LICENSE](LICENSE) and [licenses](licenses).
