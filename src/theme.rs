//! Windows accent palette -> the seven CSS colors Steamy Injector exposes to skins.
//!
//! `HKCU\Software\Microsoft\Windows\CurrentVersion\Explorer\Accent\AccentPalette` is a REG_BINARY of
//! 8 swatches, 4 bytes each (R, G, B, unused). Order: Light3, Light2, Light1, Accent, Dark1, Dark2, Dark3
//! (+ one spare). With the default Windows blue this reads 99EBFF 4CC2FF 0091F8 0078D4 0067C0 003E92 001A68.
//! If the value is missing, the default blue is used.

/// Order matches `js::ACCENT_NAMES`: Accent, Light1, Light2, Light3, Dark1, Dark2, Dark3.
pub fn default_accents() -> [String; 7] {
    [
        "#0078d4", "#0091f8", "#4cc2ff", "#99ebff", "#0067c0", "#003e92", "#001a68",
    ]
    .map(String::from)
}

pub fn accents_from_palette(palette: &[u8]) -> Option<[String; 7]> {
    if palette.len() < 28 {
        return None;
    }
    let hex = |swatch: usize| {
        let i = swatch * 4;
        format!(
            "#{:02x}{:02x}{:02x}",
            palette[i],
            palette[i + 1],
            palette[i + 2]
        )
    };
    Some([hex(3), hex(2), hex(1), hex(0), hex(4), hex(5), hex(6)])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_windows_blue_palette_roundtrips_to_defaults() {
        let palette: [u8; 32] = [
            0x99, 0xeb, 0xff, 0x00, 0x4c, 0xc2, 0xff, 0x00, 0x00, 0x91, 0xf8, 0x00, 0x00, 0x78,
            0xd4, 0x00, 0x00, 0x67, 0xc0, 0x00, 0x00, 0x3e, 0x92, 0x00, 0x00, 0x1a, 0x68, 0x00,
            0xf7, 0x63, 0x0c, 0x00,
        ];
        assert_eq!(accents_from_palette(&palette).unwrap(), default_accents());
    }

    #[test]
    fn short_palette_is_rejected() {
        assert!(accents_from_palette(&[0; 12]).is_none());
    }
}
