//! Ids of controller models, SDL's `SDL_GUID`.

use std::fmt;
use std::str::FromStr;

use crate::Error;
use crate::hid::Bus;

/// Names a model of controller in the mapping database. All controllers of the
/// same model have the same one.
///
/// SDL's text form is 32 hexadecimal digits. It is what [`fmt::Display`] gives
/// and [`FromStr`] reads.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct Guid(pub [u8; 16]);

impl Guid {
    /// The driver that the id is from: `h` for those that read HID reports.
    pub(crate) const DRIVER_HID: u8 = b'h';

    /// The driver that the id is from: `x` for XInput.
    pub(crate) const DRIVER_XINPUT: u8 = b'x';

    /// `SDL_CreateJoystickGUID`.
    pub(crate) fn new(
        bus: Bus,
        (vendor_id, product_id, version): (u16, u16, u16),
        manufacturer: &str,
        product: &str,
        driver: u8,
    ) -> Self {
        let crc = if manufacturer.is_empty() || product.is_empty() {
            crc16(0, product.as_bytes())
        } else {
            let crc = crc16(0, manufacturer.as_bytes());
            crc16(crc16(crc, b" "), product.as_bytes())
        };
        // SDL calls everything USB that isn't Bluetooth.
        let bus = if bus == Bus::Bluetooth { 5 } else { 3 };
        let mut guid = Self::default();
        guid.set(0, bus);
        guid.set(1, crc);
        if vendor_id != 0 {
            guid.set(2, vendor_id);
            guid.set(4, product_id);
            guid.set(6, version);
        } else {
            // The start of the name, always with a zero behind it.
            let space = if driver == 0 { 11 } else { 9 };
            let name = &product.as_bytes()[..product.len().min(space)];
            guid.0[4..][..name.len()].copy_from_slice(name);
        }
        guid.0[14] = driver.max(guid.0[14]);
        guid
    }

    fn get(&self, index: usize) -> u16 {
        u16::from_le_bytes([self.0[index * 2], self.0[index * 2 + 1]])
    }

    fn set(&mut self, index: usize, value: u16) {
        self.0[index * 2..][..2].copy_from_slice(&value.to_le_bytes());
    }

    /// Whether the id has the usual form with vendor and product. Others have
    /// a part of the controller's name there.
    fn has_ids(&self) -> bool {
        const VIRTUAL: u16 = 0xff;
        let bus = self.get(0);
        (bus < u16::from(b' ') || bus == VIRTUAL) && self.get(3) == 0 && self.get(5) == 0
    }

    /// The USB vendor id, or 0 if this has none.
    pub fn vendor_id(&self) -> u16 {
        if self.has_ids() { self.get(2) } else { 0 }
    }

    /// The USB product id, or 0 if this has none.
    pub fn product_id(&self) -> u16 {
        if self.has_ids() { self.get(4) } else { 0 }
    }

    /// The checksum of the controller's name, or 0.
    pub(crate) fn crc(&self) -> u16 {
        const VIRTUAL: u16 = 0xff;
        let bus = self.get(0);
        if bus < u16::from(b' ') || bus == VIRTUAL {
            self.get(1)
        } else {
            0
        }
    }

    pub(crate) fn with_crc(mut self, crc: u16) -> Self {
        self.set(1, crc);
        self
    }

    /// Uses another name than the one the controller has for itself.
    pub(crate) fn with_name(self, name: &str) -> Self {
        self.with_crc(crc16(0, name.as_bytes()))
    }

    /// The version, in which some drivers say more about the controller.
    pub(crate) fn version(&self) -> u16 {
        if self.has_ids() { self.get(6) } else { 0 }
    }

    pub(crate) fn with_version(mut self, version: u16) -> Self {
        self.set(6, version);
        self
    }

    pub(crate) fn without_version(self) -> Self {
        self.with_version(0)
    }

    /// Uses the number that the system has for the kind of connection.
    pub(crate) fn with_bus(mut self, bus: u16) -> Self {
        self.set(0, bus);
        self
    }

    /// Adds what kind of device the driver says that this is.
    pub(crate) fn with_type(mut self, kind: u8) -> Self {
        self.0[15] = kind;
        self
    }

    /// What `with_type` has added.
    pub(crate) fn driver_type(&self) -> u8 {
        self.0[15]
    }

    pub(crate) fn is_xinput(&self) -> bool {
        self.0[14] == Self::DRIVER_XINPUT
    }

    pub(crate) fn is_hid(&self) -> bool {
        self.0[14] == Self::DRIVER_HID
    }
}

impl fmt::Display for Guid {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.iter().try_for_each(|byte| write!(f, "{byte:02x}"))
    }
}

impl FromStr for Guid {
    type Err = Error;

    fn from_str(s: &str) -> Result<Self, Error> {
        let digits = s.as_bytes();
        if digits.len() != 32 || !digits.iter().all(u8::is_ascii_hexdigit) {
            return Err(Error::InvalidMapping(format!("{s:?} is no GUID")));
        }
        let mut guid = Self::default();
        for (byte, pair) in guid.0.iter_mut().zip(digits.chunks(2)) {
            let digit = |c: u8| char::from(c).to_digit(16).unwrap_or(0) as u8;
            *byte = digit(pair[0]) << 4 | digit(pair[1]);
        }
        Ok(guid)
    }
}

/// `SDL_crc16`, which is CRC-16/ARC.
fn crc16(crc: u16, data: &[u8]) -> u16 {
    data.iter().fold(crc, |crc, &byte| {
        (0..8).fold(crc ^ u16::from(byte), |crc, _| {
            (crc >> 1) ^ if crc & 1 == 0 { 0 } else { 0xa001 }
        })
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn crc_is_the_standard_one() {
        assert_eq!(crc16(0, b"123456789"), 0xbb3d);
    }

    #[test]
    fn text_and_parts() {
        let guid = Guid::new(Bus::Usb, (0x2dc8, 0x6012, 0x0114), "", "", b'h');
        assert_eq!(guid.to_string(), "03000000c82d00001260000014016800");
        assert_eq!(guid.to_string().parse::<Guid>().unwrap(), guid);
        assert_eq!((guid.vendor_id(), guid.product_id()), (0x2dc8, 0x6012));
        assert_eq!(guid.crc(), 0);
        assert!(guid.is_hid());

        let split = Guid::new(Bus::Bluetooth, (1, 2, 3), "123", "56789", b'h');
        assert_eq!(split.crc(), crc16(0, b"123 56789"));
        assert_eq!(split.0[0], 5);
        let named = Guid::new(Bus::Bluetooth, (0, 0, 0), "", "A long name of a pad", 0);
        assert_eq!(&named.0[4..], b"A long name\0");
        assert!("03".parse::<Guid>().is_err());
        assert!("é3000000c82d0000126000001401680".parse::<Guid>().is_err());
    }
}
