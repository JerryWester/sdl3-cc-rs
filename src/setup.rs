//! Finds out what the parts of a controller are by asking the player for one
//! after the other. SDL's test program for controllers does the same.

use std::time::Duration;

use crate::gamepad::{Gamepad, GamepadId};
use crate::joystick::{Joystick, hat};
use crate::types::{Axis, Button};

/// Nothing may have changed for this long before the values count as those at
/// rest.
const SETTLE_TIME: Duration = Duration::from_millis(300);
/// Contacts bounce, and a trigger's button and axis don't end together.
const RELEASE_TIME: Duration = Duration::from_millis(50);
/// What an axis may change by while nobody moves it.
const MAX_NOISE: i32 = 3277;
/// How far an axis has to be from its rest to be the answer.
const MIN_TRAVEL: i32 = 16384;
/// How close to its rest it has to be again. Old sticks don't return fully.
const MAX_REST: i32 = 8192;

/// What a [`MappingSetup`] asks the player for.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum SetupPart {
    /// Press this button.
    Button(Button),
    /// Pull this trigger or move this stick, [right](Axis::LeftX) or
    /// [up](Axis::LeftY).
    Axis(Axis),
}

impl SetupPart {
    /// What a controller usually has, in the order in which it is asked for.
    /// The buttons on the back are at the end, because few have them.
    pub const USUAL: &[Self] = &[
        Self::Button(Button::South),
        Self::Button(Button::East),
        Self::Button(Button::West),
        Self::Button(Button::North),
        Self::Button(Button::DpadUp),
        Self::Button(Button::DpadDown),
        Self::Button(Button::DpadLeft),
        Self::Button(Button::DpadRight),
        Self::Axis(Axis::LeftX),
        Self::Axis(Axis::LeftY),
        Self::Axis(Axis::RightX),
        Self::Axis(Axis::RightY),
        Self::Button(Button::LeftStick),
        Self::Button(Button::RightStick),
        Self::Button(Button::LeftShoulder),
        Self::Button(Button::RightShoulder),
        Self::Axis(Axis::LeftTrigger),
        Self::Axis(Axis::RightTrigger),
        Self::Button(Button::Back),
        Self::Button(Button::Start),
        Self::Button(Button::Guide),
        Self::Button(Button::LeftPaddle1),
        Self::Button(Button::RightPaddle1),
        Self::Button(Button::LeftPaddle2),
        Self::Button(Button::RightPaddle2),
    ];

    /// Words for the player, in English, such as "Press up on the D-pad".
    ///
    /// For the four main buttons, a picture helps to avoid mix-ups: what is
    /// printed on them differs, so the words can only say where they are.
    pub fn prompt(self) -> &'static str {
        match self {
            Self::Button(button) => match button {
                Button::South => "Of the four main buttons, press the lowest",
                Button::East => "Of the four main buttons, press the rightmost",
                Button::West => "Of the four main buttons, press the leftmost",
                Button::North => "Of the four main buttons, press the highest",
                Button::Back => "Press Back, Select, Share or Minus",
                Button::Guide => "Press Home, or the button with the logo",
                Button::Start => "Press Start, Menu, Options or Plus",
                Button::LeftStick => "Press the left stick down, like a button",
                Button::RightStick => "Press the right stick down, like a button",
                Button::LeftShoulder => "Press the left shoulder button, above the trigger",
                Button::RightShoulder => "Press the right shoulder button, above the trigger",
                Button::DpadUp => "Press up on the D-pad",
                Button::DpadDown => "Press down on the D-pad",
                Button::DpadLeft => "Press left on the D-pad",
                Button::DpadRight => "Press right on the D-pad",
                Button::RightPaddle1 => "Press the upper extra button for the right hand",
                Button::LeftPaddle1 => "Press the upper extra button for the left hand",
                Button::RightPaddle2 => "Press the lower extra button for the right hand",
                Button::LeftPaddle2 => "Press the lower extra button for the left hand",
                Button::Touchpad => "Press the touchpad down",
                _ => "Press another button",
            },
            Self::Axis(axis) => match axis {
                Axis::LeftX => "Push the left stick to the right, then let go",
                Axis::LeftY => "Push the left stick up, then let go",
                Axis::RightX => "Push the right stick to the right, then let go",
                Axis::RightY => "Push the right stick up, then let go",
                Axis::LeftTrigger => "Pull the left trigger all the way, then let go",
                Axis::RightTrigger => "Pull the right trigger all the way, then let go",
            },
        }
    }

    fn name(self) -> &'static str {
        match self {
            Self::Button(button) => button.name(),
            Self::Axis(axis) => axis.name(),
        }
    }

    fn is_trigger(self) -> bool {
        matches!(self, Self::Axis(axis) if axis.is_trigger())
    }

    fn is_stick(self) -> bool {
        matches!(self, Self::Axis(axis) if !axis.is_trigger())
    }
}

/// What a [`MappingSetup`] makes of the player's input.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SetupAnswer {
    /// This part is known now, and the next one is asked for.
    Accepted(SetupPart),
    /// It was the input of this other part. The same part is asked for again.
    AlreadyUsed(SetupPart),
    /// A button was pressed where a stick is asked for, which is asked for again.
    NotAStick,
}

/// A numbered part, or a half of an axis.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RawInput {
    Button(usize),
    Hat { hat: usize, mask: u8 },
    Axis { axis: usize, range: Range },
}

/// The part of an axis that is used.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Range {
    Full,
    Inverted,
    Positive,
    Negative,
}

impl RawInput {
    /// As in a mapping.
    fn text(self) -> String {
        match self {
            Self::Button(button) => format!("b{button}"),
            Self::Hat { hat, mask } => format!("h{hat}.{mask}"),
            Self::Axis { axis, range } => match range {
                Range::Full => format!("a{axis}"),
                Range::Inverted => format!("a{axis}~"),
                Range::Positive => format!("+a{axis}"),
                Range::Negative => format!("-a{axis}"),
            },
        }
    }

    /// Whether one input can't be two parts that have these.
    fn overlaps(self, other: Self) -> bool {
        match (self, other) {
            (Self::Axis { axis: a, range: r }, Self::Axis { axis: b, range: s }) => {
                let halves = [(r, s), (s, r)];
                a == b && !halves.contains(&(Range::Positive, Range::Negative))
            }
            _ => self == other,
        }
    }
}

/// What has been found out about one part.
#[derive(Debug)]
struct Found {
    part: SetupPart,
    input: RawInput,
    /// Buttons that are pressed together with a trigger.
    others: Vec<RawInput>,
}

/// The state of all numbered parts.
#[derive(Clone, Debug, Default, PartialEq)]
struct Sample {
    axes: Vec<i32>,
    buttons: Vec<bool>,
    hats: Vec<u8>,
}

impl Sample {
    fn new(joystick: &Joystick) -> Self {
        Self {
            axes: joystick.axes().map(i32::from).collect(),
            buttons: joystick.buttons().to_vec(),
            hats: joystick.hats().to_vec(),
        }
    }

    fn is_like(&self, other: &Self) -> bool {
        let mut axes = self.axes.iter().zip(&other.axes);
        self.buttons == other.buttons
            && self.hats == other.hats
            && self.axes.len() == other.axes.len()
            && axes.all(|(a, b)| (a - b).abs() <= MAX_NOISE)
    }
}

/// What the player does for one part, from the first input until all is released.
#[derive(Debug, Default)]
struct Press {
    /// Buttons and hats, in the order of their presses.
    switches: Vec<RawInput>,
    /// For each axis the value that was farthest from its rest.
    farthest: Vec<i32>,
    released_at: Option<Duration>,
}

#[derive(Debug)]
enum Phase {
    /// Waits for the controller to be at rest. Has what it was like last, and
    /// since when.
    Settling(Option<(Sample, Duration)>),
    Waiting,
    Pressed(Press),
}

/// Makes a mapping for a controller by asking the player for its parts.
///
/// This is for controllers whose mapping is missing or wrong, see
/// [`Gamepad::has_mapping`] and [`Gamepad::is_mapping_a_guess`]. The program
/// shows what to do and keeps the result:
///
/// ```no_run
/// # let mut gamepads = sdl3_cc_rs::Gamepads::new()?;
/// # let id = gamepads.iter().next().unwrap().id();
/// use sdl3_cc_rs::MappingSetup;
///
/// let mut setup = MappingSetup::new(gamepads.get(id).unwrap());
/// while let Some(part) = setup.part() {
///     // Show `part.prompt()`, and keys for `skip`, `back` and for an early end.
///     gamepads.update();
///     let Some(gamepad) = gamepads.get(id) else { break };
///     setup.update(gamepad);
/// }
/// let mapping = setup.mapping();
/// gamepads.add_mapping(&mapping)?;
/// // Save `mapping`, and give it to `add_mapping` at the next start.
/// # Ok::<(), sdl3_cc_rs::Error>(())
/// ```
///
/// In the meantime the controller has its usual events, which the program should
/// ignore. In browsers a mapping fits only the browser that it was made in.
#[derive(Debug)]
pub struct MappingSetup {
    gamepad: GamepadId,
    /// The start of the mapping, with the GUID and name.
    start: String,
    /// The end, with what isn't asked for.
    end: String,
    parts: Vec<SetupPart>,
    current: usize,
    found: Vec<Found>,
    rest: Sample,
    phase: Phase,
}

impl MappingSetup {
    /// Asks for [`SetupPart::USUAL`].
    pub fn new(gamepad: &Gamepad) -> Self {
        Self::with_parts(gamepad, SetupPart::USUAL)
    }

    /// Asks for these parts only. The mapping won't have any others.
    pub fn with_parts(gamepad: &Gamepad, parts: &[SetupPart]) -> Self {
        let mapping = gamepad.mapping();
        let mut fields = mapping.split(',');
        let start = fields.by_ref().take(2).map(|field| format!("{field},"));
        let start = start.collect();
        // The family, and what is printed on the buttons.
        let is_kept = |field: &&str| {
            let (name, value) = field.split_once(':').unwrap_or_default();
            matches!(name, "type" | "face" | "platform")
                || (name == "hint" && value.starts_with('!') && value.contains("_LABELS"))
        };
        let end = fields.filter(is_kept).map(|field| format!("{field},"));
        Self {
            gamepad: gamepad.id(),
            start,
            end: end.collect(),
            parts: parts.to_vec(),
            current: 0,
            found: Vec::new(),
            rest: Sample::default(),
            phase: Phase::Settling(None),
        }
    }

    /// The controller that this is for.
    pub fn gamepad(&self) -> GamepadId {
        self.gamepad
    }

    /// What the player should do now. `None` at the end.
    pub fn part(&self) -> Option<SetupPart> {
        self.parts.get(self.current).copied()
    }

    /// How many parts have been answered or skipped, and how many there are.
    pub fn progress(&self) -> (usize, usize) {
        (self.current, self.parts.len())
    }

    /// Whether the player has to let go of everything before this goes on.
    pub fn is_waiting_for_release(&self) -> bool {
        self.part().is_some() && !matches!(self.phase, Phase::Waiting)
    }

    /// Goes on without the current part, for one that the controller doesn't
    /// have.
    pub fn skip(&mut self) {
        self.go_to((self.current + 1).min(self.parts.len()));
    }

    /// Asks for the last part again, also if it was skipped.
    pub fn back(&mut self) {
        self.go_to(self.current.saturating_sub(1));
        let part = self.part();
        self.found.retain(|found| Some(found.part) != part);
    }

    fn go_to(&mut self, index: usize) {
        self.current = index;
        // Something could have been held when the last values were taken.
        self.phase = Phase::Settling(None);
    }

    /// Looks at the controller. Call this after each
    /// [`Gamepads::update`](crate::Gamepads::update). Any other controller than
    /// the one that this is for is ignored.
    pub fn update(&mut self, gamepad: &Gamepad) -> Option<SetupAnswer> {
        if gamepad.id() != self.gamepad {
            return None;
        }
        self.update_at(gamepad.joystick(), gamepad.now())
    }

    pub(crate) fn update_at(&mut self, joystick: &Joystick, now: Duration) -> Option<SetupAnswer> {
        let part = self.part()?;
        let sample = Sample::new(joystick);
        match &mut self.phase {
            Phase::Settling(last) => {
                match last {
                    Some((last, since)) if last.is_like(&sample) => {
                        if now.saturating_sub(*since) >= SETTLE_TIME {
                            self.rest = sample;
                            self.phase = Phase::Waiting;
                        }
                    }
                    _ => *last = Some((sample, now)),
                }
                return None;
            }
            Phase::Waiting => {
                // The button that has started this could have been held.
                for (rest, &is_down) in self.rest.buttons.iter_mut().zip(&sample.buttons) {
                    *rest &= is_down;
                }
                for (rest, &value) in self.rest.hats.iter_mut().zip(&sample.hats) {
                    if value == hat::CENTERED {
                        *rest = value;
                    }
                }
                if self.is_at_rest(&sample, MIN_TRAVEL - 1) {
                    return None;
                }
                self.phase = Phase::Pressed(Press {
                    farthest: self.rest.axes.clone(),
                    ..Default::default()
                });
            }
            Phase::Pressed(_) => {}
        }
        let is_released = self.is_at_rest(&sample, MAX_REST);
        let Phase::Pressed(press) = &mut self.phase else {
            return None;
        };
        press.add(&self.rest, &sample);
        if !is_released {
            press.released_at = None;
            return None;
        }
        if now.saturating_sub(*press.released_at.get_or_insert(now)) < RELEASE_TIME {
            return None;
        }
        let press = std::mem::take(press);
        self.phase = Phase::Waiting;
        self.answer(part, press)
    }

    fn is_at_rest(&self, sample: &Sample, max_distance: i32) -> bool {
        let mut axes = self.rest.axes.iter().zip(&sample.axes);
        self.rest.buttons == sample.buttons
            && self.rest.hats == sample.hats
            && axes.all(|(rest, value)| (value - rest).abs() <= max_distance)
    }

    fn answer(&mut self, part: SetupPart, press: Press) -> Option<SetupAnswer> {
        let axis = press.axis(&self.rest, part);
        let switch = press.switches.first().copied();
        let input = if part.is_stick() {
            let Some(axis) = axis else {
                return Some(SetupAnswer::NotAStick);
            };
            axis
        } else if part.is_trigger() {
            // Many have a button too, but the axis tells more.
            axis.or(switch)?
        } else {
            // A stick moves when it is pressed.
            switch.or(axis)?
        };
        let old = self.found.iter().find(|found| {
            found.input.overlaps(input) || found.others.iter().any(|other| other.overlaps(input))
        });
        if let Some(old) = old {
            return Some(SetupAnswer::AlreadyUsed(old.part));
        }
        let others = if part.is_trigger() {
            press.switches
        } else {
            Vec::new()
        };
        self.found.push(Found {
            part,
            input,
            others,
        });
        self.current += 1;
        Some(SetupAnswer::Accepted(part))
    }

    /// The mapping from the answers until now, for
    /// [`Gamepads::add_mapping`](crate::Gamepads::add_mapping). Parts without an
    /// answer are not in it.
    pub fn mapping(&self) -> String {
        let mut line = self.start.clone();
        for found in &self.found {
            line += &format!("{}:{},", found.part.name(), found.input.text());
        }
        line + &self.end
    }
}

impl Press {
    fn add(&mut self, rest: &Sample, sample: &Sample) {
        let buttons = sample.buttons.iter().zip(&rest.buttons).enumerate();
        let buttons = buttons.filter(|(_, (is_down, was_down))| **is_down && !**was_down);
        let buttons = buttons.map(|(button, _)| RawInput::Button(button));
        let hats = sample.hats.iter().zip(&rest.hats).enumerate();
        // Between two directions it isn't clear yet which one is meant.
        let hats = hats.filter(|(_, (value, rest))| value != rest && value.is_power_of_two());
        let hats = hats.map(|(hat, (&mask, _))| RawInput::Hat { hat, mask });
        for switch in buttons.chain(hats) {
            if !self.switches.contains(&switch) {
                self.switches.push(switch);
            }
        }
        for ((farthest, rest), &value) in self.farthest.iter_mut().zip(&rest.axes).zip(&sample.axes)
        {
            if (value - rest).abs() > (*farthest - rest).abs() {
                *farthest = value;
            }
        }
    }

    /// The axis that was moved most, and what of it `part` needs.
    fn axis(&self, rest: &Sample, part: SetupPart) -> Option<RawInput> {
        let axes = self.farthest.iter().zip(&rest.axes).enumerate();
        let (axis, distance, rest) = axes
            .map(|(axis, (farthest, &rest))| (axis, farthest - rest, rest))
            .max_by_key(|(_, distance, _)| distance.abs())
            .filter(|(_, distance, _)| distance.abs() >= MIN_TRAVEL)?;
        let is_positive = distance > 0;
        let range = match part {
            // Right is positive and up is negative.
            SetupPart::Axis(Axis::LeftX | Axis::RightX) if is_positive => Range::Full,
            SetupPart::Axis(Axis::LeftY | Axis::RightY) if !is_positive => Range::Full,
            _ if part.is_stick() => Range::Inverted,
            _ if rest < -MIN_TRAVEL => Range::Full,
            _ if rest > MIN_TRAVEL => Range::Inverted,
            _ if is_positive => Range::Positive,
            _ => Range::Negative,
        };
        Some(RawInput::Axis { axis, range })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const LT: SetupPart = SetupPart::Axis(Axis::LeftTrigger);
    const RT: SetupPart = SetupPart::Axis(Axis::RightTrigger);

    /// A setup and the controller that it is for, without a `Gamepad`.
    struct Player {
        setup: MappingSetup,
        joystick: Joystick,
        now: Duration,
    }

    impl Player {
        fn new(parts: &[SetupPart], axes: &[i16]) -> Self {
            let mut this = Self {
                setup: MappingSetup {
                    gamepad: GamepadId(1),
                    start: String::new(),
                    end: String::new(),
                    parts: parts.to_vec(),
                    current: 0,
                    found: Vec::new(),
                    rest: Sample::default(),
                    phase: Phase::Settling(None),
                },
                joystick: Joystick::with_rest(axes, 8),
                now: Duration::ZERO,
            };
            this.wait(400);
            this
        }

        /// Lets time pass at 100 frames per second. Returns the last answer.
        fn wait(&mut self, milliseconds: u64) -> Option<SetupAnswer> {
            let mut answer = None;
            for _ in 0..milliseconds / 10 {
                self.now += Duration::from_millis(10);
                answer = self.setup.update_at(&self.joystick, self.now).or(answer);
            }
            answer
        }

        fn press(&mut self, button: usize) -> Option<SetupAnswer> {
            self.joystick.send_button(button, true);
            assert_eq!(self.wait(100), None);
            self.joystick.send_button(button, false);
            self.wait(100)
        }

        fn hat(&mut self, values: &[u8]) -> Option<SetupAnswer> {
            for &value in values {
                self.joystick.send_hat(0, value);
                assert_eq!(self.wait(30), None);
            }
            self.joystick.send_hat(0, hat::CENTERED);
            self.wait(100)
        }

        /// Moves an axis there and back.
        fn push(&mut self, axis: usize, value: i16) -> Option<SetupAnswer> {
            let rest = self.joystick.axes().nth(axis).unwrap();
            for value in [rest / 2 + value / 2, value, rest / 2 + value / 2] {
                self.joystick.send_axis(axis, value);
                assert_eq!(self.wait(30), None);
            }
            self.joystick.send_axis(axis, rest);
            self.wait(100)
        }
    }

    fn buttons<const N: usize>(buttons: [Button; N]) -> [SetupPart; N] {
        buttons.map(SetupPart::Button)
    }

    #[test]
    fn buttons_and_hats() {
        let parts = buttons([Button::South, Button::DpadUp, Button::DpadRight]);
        let mut player = Player::new(&parts, &[0, 0]);
        assert!(!player.setup.is_waiting_for_release());
        assert_eq!(player.press(5), Some(SetupAnswer::Accepted(parts[0])));
        assert_eq!(player.press(5), Some(SetupAnswer::AlreadyUsed(parts[0])));
        assert_eq!(player.hat(&[1]), Some(SetupAnswer::Accepted(parts[1])));
        // It slips over the corner.
        let answer = player.hat(&[3, 2, 6]);
        assert_eq!(answer, Some(SetupAnswer::Accepted(parts[2])));
        assert_eq!(player.setup.part(), None);
        assert_eq!(player.setup.progress(), (3, 3));
        assert_eq!(player.press(1), None);
        assert_eq!(player.setup.mapping(), "a:b5,dpup:h0.1,dpright:h0.2,");
    }

    #[test]
    fn sticks_can_be_upside_down() {
        let parts = [Axis::LeftX, Axis::LeftY, Axis::RightX, Axis::RightY].map(SetupPart::Axis);
        // The last axis doesn't rest in the middle, and the first is worn out.
        let mut player = Player::new(&parts, &[2500, 0, 0, -900]);
        player.push(0, 32767);
        player.push(1, 32767);
        assert_eq!(player.press(3), Some(SetupAnswer::NotAStick));
        assert_eq!(
            player.push(1, 32767),
            Some(SetupAnswer::AlreadyUsed(parts[1]))
        );
        player.push(2, -32768);
        player.push(3, -32768);
        let mapping = player.setup.mapping();
        assert_eq!(mapping, "leftx:a0,lefty:a1~,rightx:a2~,righty:a3,");
    }

    #[test]
    fn a_stick_that_goes_askew_is_clear() {
        let parts = [SetupPart::Axis(Axis::LeftX)];
        let mut player = Player::new(&parts, &[0, 0]);
        player.joystick.send_axis(1, 20000);
        player.wait(50);
        player.push(0, 32767);
        player.joystick.send_axis(1, 3000);
        player.wait(100);
        assert_eq!(player.setup.mapping(), "leftx:a0,");
    }

    #[test]
    fn triggers_can_rest_anywhere() {
        let mut player = Player::new(&[LT, RT], &[-32768, 32767]);
        player.push(0, 32767);
        player.push(1, -32768);
        assert_eq!(player.setup.mapping(), "lefttrigger:a0,righttrigger:a1~,");
        // Two on one axis.
        let mut player = Player::new(&[LT, RT], &[0]);
        player.push(0, 32767);
        player.push(0, -32768);
        assert_eq!(player.setup.mapping(), "lefttrigger:+a0,righttrigger:-a0,");
        // One that rests in the middle, and one without an axis.
        let mut player = Player::new(&[LT, RT], &[0]);
        player.push(0, 32767);
        assert_eq!(player.press(7), Some(SetupAnswer::Accepted(RT)));
        assert_eq!(player.setup.mapping(), "lefttrigger:+a0,righttrigger:b7,");
    }

    #[test]
    fn a_trigger_has_a_button_too() {
        let back = SetupPart::Button(Button::Back);
        for button_first in [true, false] {
            let mut player = Player::new(&[LT, back], &[-32768]);
            player.joystick.send_button(6, button_first);
            player.wait(20);
            player.joystick.send_axis(0, 32767);
            player.joystick.send_button(6, true);
            player.wait(50);
            player.joystick.send_axis(0, -32768);
            // Less than the time for which all has to be released.
            player.joystick.send_button(6, false);
            player.wait(100);
            assert_eq!(player.setup.mapping(), "lefttrigger:a0,");
            // Its button is no other part.
            assert_eq!(player.press(6), Some(SetupAnswer::AlreadyUsed(LT)));
            assert_eq!(player.press(2), Some(SetupAnswer::Accepted(back)));
        }
    }

    #[test]
    fn a_stick_wobbles_when_it_is_pressed() {
        let parts = buttons([Button::LeftStick]);
        let mut player = Player::new(&parts, &[0]);
        player.joystick.send_axis(0, 20000);
        player.wait(30);
        player.press(4);
        player.joystick.send_axis(0, 0);
        player.wait(100);
        assert_eq!(player.setup.mapping(), "leftstick:b4,");
    }

    #[test]
    fn a_dpad_can_be_axes() {
        let parts = buttons([Button::DpadLeft, Button::DpadRight]);
        let mut player = Player::new(&parts, &[0]);
        player.push(0, -32768);
        player.push(0, 32767);
        assert_eq!(player.setup.mapping(), "dpleft:-a0,dpright:+a0,");
    }

    #[test]
    fn a_button_that_is_held_at_the_start_does_not_count() {
        let parts = buttons([Button::South]);
        let mut player = Player::new(&parts, &[0]);
        player.joystick.send_button(3, true);
        player.setup.go_to(0);
        assert_eq!(player.wait(500), None);
        player.joystick.send_button(3, false);
        assert_eq!(player.wait(500), None);
        assert_eq!(player.press(3), Some(SetupAnswer::Accepted(parts[0])));
    }

    #[test]
    fn parts_can_be_skipped_and_repeated() {
        let parts = buttons([Button::South, Button::East, Button::West]);
        let mut player = Player::new(&parts, &[0]);
        player.setup.back();
        player.wait(400);
        player.press(0);
        player.press(1);
        player.setup.back();
        assert!(player.setup.is_waiting_for_release());
        assert_eq!(player.setup.part(), Some(parts[1]));
        player.wait(400);
        player.setup.skip();
        player.wait(400);
        player.press(1);
        player.setup.skip();
        assert_eq!(player.setup.mapping(), "a:b0,x:b1,");
        player.setup.back();
        player.setup.back();
        player.setup.back();
        player.wait(400);
        assert_eq!(player.press(2), Some(SetupAnswer::Accepted(parts[0])));
        assert_eq!(player.setup.mapping(), "a:b2,");
    }
}
