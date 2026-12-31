//! USB vendor and product ids, from SDL's `usb_ids.h`.

pub const VENDOR_8BITDO: u16 = 0x2dc8;
pub const VENDOR_VALVE: u16 = 0x28de;

/// The Steam Controller of 2026 and its two dongles.
pub const STEAM_CONTROLLER_2: u16 = 0x1302;
pub const STEAM_CONTROLLER_2_BT: u16 = 0x1303;
pub const STEAM_PROTEUS_DONGLE: u16 = 0x1304;
pub const STEAM_NEREID_DONGLE: u16 = 0x1305;

/// Turned on with B and Start, as the next three are.
pub const SF30_PRO: u16 = 0x6000;
pub const SF30_PRO_BT: u16 = 0x6100;
pub const SN30_PRO: u16 = 0x6001;
pub const SN30_PRO_BT: u16 = 0x6101;
/// In the mode D, as the next three are.
pub const PRO_2: u16 = 0x6003;
pub const PRO_2_BT: u16 = 0x6006;
pub const PRO_3: u16 = 0x6009;
pub const ULTIMATE_2_BT: u16 = 0x6011;
/// In the mode BT.
pub const ULTIMATE_2_WIRELESS: u16 = 0x6012;
pub const ULTIMATE_2C_WIRELESS: u16 = 0x301b;
pub const ULTIMATE_2C_WIRELESS_2_4G: u16 = 0x301c;
pub const ULTIMATE_2C_WIRED: u16 = 0x301d;
pub const ULTIMATE_3: u16 = 0x202f;
