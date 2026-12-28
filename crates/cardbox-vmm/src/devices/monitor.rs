//! What the monitor says of itself.

use cardbox_core::Resolution;

/// The EDID 1.4 block of a digital monitor whose native resolution is `r`
/// at 60 Hz (CVT reduced blanking), with the usual ones: larger ones too,
/// because Windows only offers what is here.
pub(super) fn edid(r: Resolution) -> [u8; 128] {
    let (w, h) = (r.width as u32, r.height as u32);
    let mut e = [0u8; 128];
    e[1..7].fill(0xFF);
    e[8..10].copy_from_slice(&[0x0C, 0x58]); // manufacturer "CBX"
    e[10] = 1; // product
    e[16..20].copy_from_slice(&[1, 36, 1, 4]); // made in 2026, EDID 1.4
    e[20] = 0xA5; // digital, 8 bits per colour, DisplayPort
    let mm = |pixels: u32| pixels * 254 / 960; // 96 dots per inch
    e[21] = mm(w).div_ceil(10).min(255) as u8;
    e[22] = mm(h).div_ceil(10).min(255) as u8;
    e[23] = 120; // gamma 2.2
    e[24] = 0x06; // sRGB, the first timing is the native one
    e[25..35].copy_from_slice(&[0xEE, 0x91, 0xA3, 0x54, 0x4C, 0x99, 0x26, 0x0F, 0x50, 0x54]);
    e[35] = 0x21; // 640x480, 800x600
    e[36] = 0x08; // 1024x768
    let mut standard = [[1u8, 1]; 8];
    let sizes = [
        (1920, 0x00), // 16:10
        (1920, 0xC0), // 16:9
        (1680, 0x00),
        (1600, 0xC0),
        (1440, 0x00),
        (1280, 0xC0),
        (1280, 0x00),
    ];
    for (s, (x, aspect)) in standard.iter_mut().zip(sizes) {
        *s = [(x / 8 - 31) as u8, aspect]; // 60 Hz
    }
    e[38..54].copy_from_slice(standard.as_flattened());

    // The native timing.
    let (hblank, hfront, hsync) = (160, 48, 32);
    let (vfront, vsync) = (3, 6);
    let vblank = (h * 3 / 100).max(vfront + vsync + 6);
    let clock = (w + hblank) * (h + vblank) * 60 / 10_000; // 10 kHz units
    let t = &mut e[54..72];
    t[..2].copy_from_slice(&(clock as u16).to_le_bytes());
    t[2] = w as u8;
    t[3] = hblank as u8;
    t[4] = (w >> 8 << 4 | hblank >> 8) as u8;
    t[5] = h as u8;
    t[6] = vblank as u8;
    t[7] = (h >> 8 << 4 | vblank >> 8) as u8;
    t[8] = hfront as u8;
    t[9] = hsync as u8;
    t[10] = (vfront << 4 | vsync) as u8;
    t[12] = mm(w) as u8;
    t[13] = mm(h) as u8;
    t[14] = (mm(w) >> 8 << 4 | mm(h) >> 8) as u8;
    t[17] = 0x1A; // digital separate sync, positive horizontal

    // Range limits, name and an unused descriptor.
    e[75] = 0xFD;
    e[77..90].copy_from_slice(&[
        50, 75, 15, 160, 66, 1, b'\n', b' ', b' ', b' ', b' ', b' ', b' ',
    ]);
    e[93] = 0xFC;
    e[95..108].copy_from_slice(b"CardBox\n     ");
    e[111] = 0x10;
    let sum = e.iter().fold(0u8, |a, b| a.wrapping_add(*b));
    e[127] = sum.wrapping_neg();
    e
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn edid_names_the_resolution() {
        for (width, height) in [(1280, 800), (1920, 1080), (3840, 2160)] {
            let e = edid(Resolution { width, height });
            assert_eq!(e.iter().fold(0u8, |a, b| a.wrapping_add(*b)), 0);
            // As OVMF and Linux read it.
            assert_eq!(e[56] as u16 | (e[58] as u16 & 0xF0) << 4, width);
            assert_eq!(e[59] as u16 | (e[61] as u16 & 0xF0) << 4, height);
            let clock = u16::from_le_bytes([e[54], e[55]]) as u32 * 10_000;
            let total = (width as u32 + 160) * (height as u32 + e[60] as u32);
            assert!((59..=60).contains(&(clock / total)), "{}", clock / total);
        }
    }
}
