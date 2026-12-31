//! Names of controllers.
//!
//! [`KNOWN_NAMES`] is from SDL's `controller_list.h`, Copyright (C) Valve
//! Corporation. [`device_name`] is SDL's `SDL_CreateDeviceName`. Both are
//! altered versions, see the LICENSE file.

use crate::ids::*;

/// Names that are better than what the controllers call themselves.
const KNOWN_NAMES: &[(u16, u16, &str)] = &[
    (VENDOR_8BITDO, SF30_PRO, "8Bitdo SF30 Controller"),
    (VENDOR_8BITDO, SF30_PRO_BT, "8Bitdo SF30 Controller"),
    (VENDOR_8BITDO, SN30_PRO, "8Bitdo SN30 Controller"),
    (VENDOR_8BITDO, SN30_PRO_BT, "8Bitdo SN30 Controller"),
    (VENDOR_8BITDO, PRO_2, "8Bitdo Pro 2 Controller"),
    (VENDOR_8BITDO, PRO_2_BT, "8Bitdo Pro 2 Controller"),
    (VENDOR_8BITDO, PRO_3, "8Bitdo Pro 3 Controller"),
    (
        VENDOR_8BITDO,
        ULTIMATE_2_WIRELESS,
        "8Bitdo Ultimate 2 Wireless Controller",
    ),
];

/// Starts of names, and what to put there instead.
const REPLACEMENTS: &[(&str, &str)] = &[
    ("(Standard system devices) ", ""),
    ("8BitDo Tech Ltd", "8BitDo"),
    ("ASTRO Gaming", "ASTRO"),
    ("Bensussen Deutsch & Associates,Inc.(BDA)", "BDA"),
    (
        "Guangzhou Chicken Run Network Technology Co., Ltd.",
        "GameSir",
    ),
    ("HORI CO.,LTD.", "HORI"),
    ("HORI CO.,LTD", "HORI"),
    ("Mad Catz Inc.", "Mad Catz"),
    ("Nintendo Co., Ltd.", "Nintendo"),
    ("NVIDIA Corporation ", ""),
    ("Performance Designed Products", "PDP"),
    ("QANBA USA, LLC", "Qanba"),
    ("QANBA USA,LLC", "Qanba"),
    ("Unknown ", ""),
];

/// The name to show for a controller, from its ids and what it says itself.
pub(crate) fn device_name(
    vendor_id: u16,
    product_id: u16,
    manufacturer: &str,
    product: &str,
) -> String {
    let known = KNOWN_NAMES
        .iter()
        .find(|&&(v, p, _)| (v, p) == (vendor_id, product_id));
    if let Some((.., name)) = known {
        return (*name).to_owned();
    }

    let (manufacturer, product) = (manufacturer.trim(), product.trim());
    if product.is_empty() {
        return if (vendor_id, product_id) == (0, 0) {
            "Controller".to_owned()
        } else {
            format!("0x{vendor_id:04x}/0x{product_id:04x}")
        };
    }
    // This also makes one space of several.
    let words = manufacturer
        .split(' ')
        .chain(product.split(' '))
        .filter(|word| !word.is_empty());
    let mut name = words.collect::<Vec<_>>().join(" ");
    let replacement = REPLACEMENTS.iter().find(|(prefix, _)| {
        name.get(..prefix.len())
            .is_some_and(|start| start.eq_ignore_ascii_case(prefix))
    });
    if let Some((prefix, replacement)) = replacement {
        name.replace_range(..prefix.len(), replacement);
    }
    without_repeated_start(&name).to_owned()
}

/// Removes a manufacturer that the product's name repeats, as in "Razer Razer
/// Raiju".
fn without_repeated_start(name: &str) -> &str {
    let bytes = name.as_bytes();
    for start in 1..bytes.len().saturating_sub(1) {
        let rest = &bytes[start..];
        let matching = if bytes.starts_with(b"HORI ") && rest.starts_with(b"HORl ") {
            5
        } else {
            let pairs = bytes.iter().zip(rest);
            pairs.take_while(|(a, b)| a.eq_ignore_ascii_case(b)).count()
        };
        let end = (1..=matching)
            .rev()
            .find(|&len| matches!(bytes.get(len), Some(b' ' | b'-')));
        if let Some(end) = end {
            return &name[end + 1..];
        }
    }
    name
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_are_cleaned_up() {
        let name = |manufacturer, product| device_name(1, 2, manufacturer, product);
        assert_eq!(
            device_name(VENDOR_8BITDO, ULTIMATE_2_WIRELESS, "8BitDo", "x"),
            "8Bitdo Ultimate 2 Wireless Controller"
        );
        assert_eq!(name("Razer", "Razer Raiju"), "Razer Raiju");
        assert_eq!(
            name("8BitDo Tech Ltd", " 8BitDo  Ultimate 2 "),
            "8BitDo Ultimate 2"
        );
        assert_eq!(name("Nintendo Co., Ltd.", "Pad"), "Nintendo Pad");
        assert_eq!(name("Maker", ""), "0x0001/0x0002");
        assert_eq!(name("", "Pad"), "Pad");
        assert_eq!(device_name(0, 0, "", ""), "Controller");
        assert_eq!(name("Größe", "Größe Pad"), "Größe Pad");
    }
}
