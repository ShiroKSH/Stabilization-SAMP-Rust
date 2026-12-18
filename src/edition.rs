//! Compatibility checks for the 32-bit Windows release used by the game.
pub const BASE: usize = 0x0040_0000;

pub fn supported(first_page: &[u8]) -> bool {
    fn check(data: &[u8]) -> Option<bool> {
        let u32_at = |i: usize| Some(u32::from_le_bytes(data.get(i..i + 4)?.try_into().ok()?));
        let pe = u32_at(60)? as usize;
        if !(64..=3584).contains(&pe) || !pe.is_multiple_of(4) {
            return None;
        }
        let optional = pe + 24;
        Some(
            data.starts_with(b"MZ")
                && u32_at(pe)? == 0x4550
                && u32_at(pe + 4)? & 0xffff == 0x14c
                && u32_at(pe + 8)? == 0x4371_01ca
                && u32_at(optional)? & 0xffff == 0x10b
                && u32_at(optional + 16)? == 0x424570
                && u32_at(optional + 28)? == BASE as u32
                && u32_at(optional + 56)? == 0x1177000,
        )
    }
    check(first_page) == Some(true)
}

#[test]
fn rejects_partial_and_relocated_images() {
    let mut image = [0; 512];
    image[..2].copy_from_slice(b"MZ");
    for (offset, number) in [
        (60, 128u32),
        (128, 0x4550),
        (132, 0x14c),
        (136, 0x437101ca),
        (152, 0x10b),
        (168, 0x424570),
        (180, 0x400000),
        (208, 0x1177000),
    ] {
        image[offset..offset + 4].copy_from_slice(&number.to_le_bytes());
    }
    assert!(supported(&image));
    for n in 0..212 {
        assert!(!supported(&image[..n]));
    }
    image[180] = 1;
    assert!(!supported(&image));
    image[60..64].fill(255);
    assert!(!supported(&image));
}
