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
| Windows | HID controllers with a driver from the table below |
| Linux, browsers | Planned, `Gamepads::new` returns an error |
| Xbox (XInput) and generic controllers | Planned |

| Controller | Tested with a real one |
| --- | --- |
| 8BitDo Ultimate 2 | Yes, on Windows over Bluetooth (Home button not checked) |
| 8BitDo Ultimate 2C, Ultimate 3, Pro 2, Pro 3, SF30 Pro, SN30 Pro | No |

Buttons (those on the back too), sticks, triggers, rumble, gyroscope,
accelerometer, battery and hotplug are there, as far as the controller has them.

An **8BitDo Ultimate 2** has to be in DInput mode or connected over Bluetooth.
For DInput mode, hold B and Home while turning it on. In XInput mode Windows
takes it for an Xbox controller, which this crate can't read yet. Rumble, motion
sensors and battery need the controller's firmware 1.03 or newer.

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
