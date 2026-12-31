//! USB vendor and product ids, from SDL's `usb_ids.h`.

pub const VENDOR_8BITDO: u16 = 0x2dc8;
pub const VENDOR_VALVE: u16 = 0x28de;
pub const VENDOR_SONY: u16 = 0x054c;
pub const VENDOR_NACON_ALT: u16 = 0x3285;
pub const VENDOR_PDP: u16 = 0x0e6f;
pub const VENDOR_RAZER: u16 = 0x1532;

#[cfg(test)]
pub const DS4: u16 = 0x05c4;
pub const DS4_DONGLE: u16 = 0x0ba0;
/// A case with more buttons around a DualShock 4.
pub const DS4_STRIKEPAD: u16 = 0x05c5;
#[cfg(test)]
pub const DS5: u16 = 0x0ce6;
pub const DS5_EDGE: u16 = 0x0df2;
pub const NACON_REVOLUTION_5_PRO_PS4_WIRELESS: u16 = 0x0d16;
pub const NACON_REVOLUTION_5_PRO_PS5_WIRELESS: u16 = 0x0d18;
pub const NACON_REVOLUTION_5_PRO_PS5_WIRED: u16 = 0x0d19;
pub const RAZER_KITSUNE: u16 = 0x1012;
pub const RAZER_RAIJU_V3_PRO_PS5_WIRED: u16 = 0x1024;
pub const RAZER_RAIJU_V3_PRO_PS5_WIRELESS: u16 = 0x1026;
pub const RAZER_WOLVERINE_V2_PRO_PS5_WIRED: u16 = 0x100b;
pub const RAZER_WOLVERINE_V2_PRO_PS5_WIRELESS: u16 = 0x100c;
pub const VICTRIX_FS_PRO: u16 = 0x0203;
pub const VICTRIX_FS_PRO_V2: u16 = 0x0207;

/// The Steam Controller of 2026 and its two dongles.
pub const STEAM_CONTROLLER_DONGLE: u16 = 0x1142;
/// All of 2015, the dongle too.
pub const STEAM_CONTROLLERS: [u16; 7] = [
    0x1101,
    0x1102,
    0x1105,
    0x1106,
    STEAM_CONTROLLER_DONGLE,
    0x1201,
    0x1202,
];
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
