//! USB vendor and product ids, from SDL's `usb_ids.h`.

pub const VENDOR_8BITDO: u16 = 0x2dc8;
pub const VENDOR_VALVE: u16 = 0x28de;
pub const VENDOR_NINTENDO: u16 = 0x057e;
pub const SWITCH_JOYCON_LEFT: u16 = 0x2006;
pub const SWITCH_JOYCON_RIGHT: u16 = 0x2007;
pub const SWITCH_JOYCON_PAIR: u16 = 0x2008;
pub const SWITCH_PRO: u16 = 0x2009;
pub const SWITCH_JOYCON_GRIP: u16 = 0x200e;
pub const SNES_CONTROLLER: u16 = 0x2017;
pub const N64_CONTROLLER: u16 = 0x2019;
pub const GENESIS_CONTROLLER: u16 = 0x201e;
pub const HORIPAD_S: (u16, u16) = (0x0f0d, 0x00dc);
pub const PDP_REALMZ_WIRELESS: (u16, u16) = (0x0e6f, 0x018c);
/// Controllers for the Switch that only send reports.
pub const SWITCH_INPUT_ONLY: [(u16, u16); 20] = [
    (0x0e6f, 0x0180),
    (0x0e6f, 0x0181),
    (0x0e6f, 0x0184),
    (0x0e6f, 0x0185),
    (0x0e6f, 0x0187),
    (0x0e6f, 0x0188),
    (0x0f0d, 0x0092),
    (0x0f0d, 0x00aa),
    (0x0f0d, 0x00c1),
    (0x0f0d, 0x00f0),
    (0x20d6, 0xa711),
    (0x20d6, 0xa712),
    (0x20d6, 0xa713),
    (0x20d6, 0xa714),
    (0x20d6, 0xa715),
    (0x20d6, 0xa716),
    (0x20d6, 0xa718),
    (0x33dd, 0x0001),
    (0x33dd, 0x0002),
    (0x33dd, 0x0003),
];
/// Those of them that look like a GameCube controller.
pub const SWITCH_GAMECUBE_STYLE: [(u16, u16); 2] = [(0x0e6f, 0x0185), (0x20d6, 0xa711)];

pub const LOGITECH_CHILLSTREAM: (u16, u16) = (0x046d, 0xcad1);
pub const SAITEK_CYBORG_V3: (u16, u16) = (0x06a3, 0xf622);
/// Not one of Nintendo's, the company is called so too.
pub const SWITCH_RETRO_CONTROLLER: (u16, u16) = (0x2563, 0x0575);

pub const VENDOR_MICROSOFT: u16 = 0x045e;
/// Those of 2016 and later, which can do Bluetooth.
pub const XBOX_ONE_BLUETOOTH: [(u16, u16); 8] = [
    (VENDOR_MICROSOFT, 0x02e0),
    (VENDOR_MICROSOFT, 0x02fd),
    (VENDOR_MICROSOFT, 0x0b20),
    (VENDOR_MICROSOFT, 0x0b05),
    (VENDOR_MICROSOFT, 0x0b22),
    // The Adaptive Controller.
    (VENDOR_MICROSOFT, 0x0b0c),
    (VENDOR_MICROSOFT, 0x0b21),
    XBOX_SERIES_BLUETOOTH,
];
pub const XBOX_ELITE_2_BLUETOOTH: [(u16, u16); 2] =
    [(VENDOR_MICROSOFT, 0x0b05), (VENDOR_MICROSOFT, 0x0b22)];
pub const XBOX_SERIES_BLUETOOTH: (u16, u16) = (VENDOR_MICROSOFT, 0x0b13);
pub const XBOX_360_WIRED: (u16, u16) = (VENDOR_MICROSOFT, 0x028e);
pub const VENDOR_SONY: u16 = 0x054c;
/// The DualShock 3 and the Sixaxis.
pub const DS3: (u16, u16) = (VENDOR_SONY, 0x0268);
pub const SHANWAN_DS3: (u16, u16) = (0x2563, 0x0523);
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

pub const VENDOR_AMAZON: u16 = 0x1949;
pub const VENDOR_AMAZON_BLUETOOTH: u16 = 0x0171;
pub const VENDOR_GOOGLE: u16 = 0x18d1;
pub const VENDOR_NVIDIA: u16 = 0x0955;
pub const VENDOR_HORI: u16 = 0x0f0d;
pub const LUNA_CONTROLLER: u16 = 0x0419;
pub const STADIA_CONTROLLER: u16 = 0x9400;
pub const SHIELD_CONTROLLER_V103: u16 = 0x7210;
pub const SHIELD_CONTROLLER_V104: u16 = 0x7214;
pub const HORI_STEAM: u16 = 0x01ab;
pub const HORI_STEAM_BLUETOOTH: u16 = 0x0196;
pub const STEAM_DECK: u16 = 0x1205;

/// One slot each of adapters for GameCube controllers, in their mode for PCs.
pub const GAMECUBE_ADAPTERS: [(u16, u16); 3] =
    [(0x0079, 0x1843), (0x0079, 0x1844), (0x0079, 0x1846)];

pub const VENDOR_FLYDIGI_V1: u16 = 0x04b4;
pub const FLYDIGI_APEX_5: (u16, u16) = (0x37d7, 0x2501);
pub const FLYDIGI_APEX_6: (u16, u16) = (0x37d7, 0x2502);
pub const FLYDIGI_VADER_5: (u16, u16) = (0x37d7, 0x2401);
pub const FLYDIGI_CONTROLLERS: [(u16, u16); 4] = [
    (VENDOR_FLYDIGI_V1, 0x2412),
    FLYDIGI_APEX_5,
    FLYDIGI_APEX_6,
    FLYDIGI_VADER_5,
];

pub const PROGCC: (u16, u16) = (0x2e8a, 0x10df);
pub const GC_ULTIMATE: (u16, u16) = (0x2e8a, 0x10dd);
pub const BONZIRI_FIREBIRD: (u16, u16) = (0x2e8a, 0x10e0);
pub const PS4_FIREBIRD: (u16, u16) = (0x2e8a, 0x10e5);
pub const VOID_GENESIS: (u16, u16) = (0x38d2, 0x1014);
pub const SINPUT_CONTROLLERS: [(u16, u16); 6] = [
    (0x2e8a, 0x10c6),
    PROGCC,
    GC_ULTIMATE,
    BONZIRI_FIREBIRD,
    PS4_FIREBIRD,
    VOID_GENESIS,
];

pub const VENDOR_ZUIKI: u16 = 0x33dd;
pub const ZUIKI_MASCON_PRO: u16 = 0x0006;
pub const ZUIKI_EVOTOP_BT: u16 = 0x0017;
pub const ZUIKI_EVOTOP_UWB: u16 = 0x001c;
pub const ZUIKI_EVOTOP: u16 = 0x001d;
pub const ZUIKI_EVOTOP_AXIS: u16 = 0x0020;
