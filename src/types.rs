//! The parts of a gamepad.

/// Makes an enum whose variants have the names of SDL's mapping strings.
macro_rules! named_enum {
    ($(#[$meta:meta])* $name:ident { $($(#[$doc:meta])* $variant:ident = $text:literal,)* }) => {
        $(#[$meta])*
        #[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
        pub enum $name { $($(#[$doc])* $variant,)* }

        impl $name {
            /// All of them, in SDL's order.
            pub const ALL: &[Self] = &[$(Self::$variant,)*];

            /// The name in SDL's mapping strings.
            pub fn name(self) -> &'static str {
                match self { $(Self::$variant => $text,)* }
            }

            /// Finds one by its name in SDL's mapping strings, in any case.
            pub fn from_name(name: &str) -> Option<Self> {
                Self::ALL.iter().copied().find(|v| v.name().eq_ignore_ascii_case(name))
            }
        }
    };
}

named_enum! {
    /// A button. The four main ones are named by where they are, because what
    /// is printed on them differs: see [`Gamepad::label`](crate::Gamepad::label).
    #[non_exhaustive]
    Button {
        /// A on an Xbox controller, Cross on a PlayStation one.
        South = "a",
        /// B on an Xbox controller, Circle on a PlayStation one.
        East = "b",
        /// X on an Xbox controller, Square on a PlayStation one.
        West = "x",
        /// Y on an Xbox controller, Triangle on a PlayStation one.
        North = "y",
        /// Back, View, Select, Share or Minus.
        Back = "back",
        /// The button with the maker's logo, or Home.
        Guide = "guide",
        /// Start, Menu, Options or Plus.
        Start = "start",
        /// The left stick, pressed.
        LeftStick = "leftstick",
        /// The right stick, pressed.
        RightStick = "rightstick",
        /// The left bumper, LB or L1.
        LeftShoulder = "leftshoulder",
        /// The right bumper, RB or R1.
        RightShoulder = "rightshoulder",
        /// The directional pad's up.
        DpadUp = "dpup",
        /// The directional pad's down.
        DpadDown = "dpdown",
        /// The directional pad's left.
        DpadLeft = "dpleft",
        /// The directional pad's right.
        DpadRight = "dpright",
        /// An additional button, such as Share or the microphone's.
        Misc1 = "misc1",
        /// The upper extra button for the right hand: R4 on an 8BitDo Ultimate 2.
        RightPaddle1 = "paddle1",
        /// The upper extra button for the left hand: L4 on an 8BitDo Ultimate 2.
        LeftPaddle1 = "paddle2",
        /// The lower extra button for the right hand: PR on an 8BitDo Ultimate 2.
        RightPaddle2 = "paddle3",
        /// The lower extra button for the left hand: PL on an 8BitDo Ultimate 2.
        LeftPaddle2 = "paddle4",
        /// The touchpad of a PlayStation controller, pressed.
        Touchpad = "touchpad",
        /// An additional button.
        Misc2 = "misc2",
        /// An additional button.
        Misc3 = "misc3",
        /// An additional button.
        Misc4 = "misc4",
        /// An additional button.
        Misc5 = "misc5",
        /// An additional button.
        Misc6 = "misc6",
    }
}

named_enum! {
    /// A stick's direction or a trigger.
    ///
    /// Sticks go from -32768 to 32767, with right and down as positive.
    /// Triggers go from 0 to 32767.
    Axis {
        /// The left stick, left to right.
        LeftX = "leftx",
        /// The left stick, up to down.
        LeftY = "lefty",
        /// The right stick, left to right.
        RightX = "rightx",
        /// The right stick, up to down.
        RightY = "righty",
        /// The left trigger, LT or L2.
        LeftTrigger = "lefttrigger",
        /// The right trigger, RT or R2.
        RightTrigger = "righttrigger",
    }
}

impl Axis {
    /// Whether this is a trigger, not a stick.
    pub fn is_trigger(self) -> bool {
        matches!(self, Self::LeftTrigger | Self::RightTrigger)
    }
}

named_enum! {
    /// The family of a controller, for choosing pictures and the like.
    #[non_exhaustive]
    #[derive(Default)]
    GamepadKind {
        /// None of the others.
        #[default]
        Standard = "standard",
        /// An Xbox 360 controller.
        Xbox360 = "xbox360",
        /// An Xbox One or Xbox Series controller.
        XboxOne = "xboxone",
        /// A PlayStation 3 controller.
        Ps3 = "ps3",
        /// A PlayStation 4 controller.
        Ps4 = "ps4",
        /// A PlayStation 5 controller.
        Ps5 = "ps5",
        /// A Nintendo Switch Pro Controller.
        SwitchPro = "switchpro",
        /// A left Joy-Con.
        JoyConLeft = "joyconleft",
        /// A right Joy-Con.
        JoyConRight = "joyconright",
        /// Two Joy-Cons used as one controller.
        JoyConPair = "joyconpair",
        /// A GameCube controller.
        GameCube = "gamecube",
        /// A Steam Controller or Steam Deck.
        Steam = "steam",
    }
}

/// What is printed on one of the four main buttons.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[allow(missing_docs)]
pub enum ButtonLabel {
    A,
    B,
    X,
    Y,
    Cross,
    Circle,
    Square,
    Triangle,
}

/// How the four main buttons are labelled.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum FaceStyle {
    /// As on an Xbox controller.
    #[default]
    Abxy,
    /// As on a GameCube controller.
    Axby,
    /// As on a Nintendo Switch controller.
    Bayx,
    /// As on a PlayStation controller.
    Sony,
}

impl FaceStyle {
    pub fn of_kind(kind: GamepadKind) -> Self {
        use GamepadKind::*;
        match kind {
            Ps3 | Ps4 | Ps5 => Self::Sony,
            SwitchPro | JoyConLeft | JoyConRight | JoyConPair => Self::Bayx,
            GameCube => Self::Axby,
            _ => Self::Abxy,
        }
    }

    pub fn from_name(name: &str) -> Option<Self> {
        Some(match name {
            "abxy" => Self::Abxy,
            "axby" => Self::Axby,
            "bayx" => Self::Bayx,
            "sony" => Self::Sony,
            _ => return None,
        })
    }

    pub fn label(self, button: Button) -> Option<ButtonLabel> {
        use ButtonLabel::*;
        // South, east, west, north.
        let labels = match self {
            Self::Abxy => [A, B, X, Y],
            Self::Axby => [A, X, B, Y],
            Self::Bayx => [B, A, Y, X],
            Self::Sony => [Cross, Circle, Square, Triangle],
        };
        labels.get(button as usize).copied()
    }
}

/// A motion sensor.
///
/// The axes are the same for both, with the controller held in front of you:
/// X points to the right, Y up and Z towards you.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum Sensor {
    /// The speed of turning around each axis in radians per second, positive
    /// for counter-clockwise when seen from the axis' positive end.
    Gyroscope,
    /// The acceleration in m/s² along each axis. It has gravity in it, so a
    /// controller at rest shows about 9.8 upwards.
    Accelerometer,
    /// The gyroscope in the left one of two Joy-Cons.
    LeftGyroscope,
    /// The accelerometer in the left one of two Joy-Cons.
    LeftAccelerometer,
    /// The gyroscope in the right one of two Joy-Cons, the same as
    /// [`Sensor::Gyroscope`].
    RightGyroscope,
    /// The accelerometer in the right one of two Joy-Cons, the same as
    /// [`Sensor::Accelerometer`].
    RightAccelerometer,
}

/// A finger on a touchpad.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Finger {
    /// Whether it touches. If not, the position is the last one that it had.
    pub is_down: bool,
    /// The position from 0 on the left to 1 on the right.
    pub x: f32,
    /// The position from 0 at the top to 1 at the bottom.
    pub y: f32,
    /// How hard it presses, from 0 to 1. This is always 1 on controllers that
    /// can't tell.
    pub pressure: f32,
}

/// What a battery does.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum PowerState {
    /// It is being used up.
    Discharging,
    /// It is being charged.
    Charging,
    /// It is full.
    Charged,
}

/// The state of a controller's battery.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Battery {
    /// What it does.
    pub state: PowerState,
    /// How full it is, from 0 to 100.
    pub percent: u8,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_go_both_ways() {
        assert_eq!(Button::ALL.len(), 26);
        for &button in Button::ALL {
            assert_eq!(Button::from_name(button.name()), Some(button));
        }
        assert_eq!(Axis::from_name("LeftX"), Some(Axis::LeftX));
        assert_eq!(Button::from_name("leftx"), None);
    }

    #[test]
    fn labels_follow_the_style() {
        assert_eq!(FaceStyle::Bayx.label(Button::South), Some(ButtonLabel::B));
        assert_eq!(FaceStyle::Axby.label(Button::East), Some(ButtonLabel::X));
        assert_eq!(FaceStyle::Abxy.label(Button::Start), None);
    }
}
