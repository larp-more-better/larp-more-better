//! An HDR10 photo's pixels as an SDR picture: the step the console's own
//! capture does when the screen is in HDR.

/// A `R10G10B10A2_UNORM` texel's red, green and blue codes (0..=1023).
pub(crate) fn rgb10_codes(p: &[u8]) -> [u16; 3] {
    let v = u32::from_le_bytes([p[0], p[1], p[2], p[3]]);
    [v, v >> 10, v >> 20].map(|c| (c & 0x3ff) as u16)
}

/// SMPTE ST 2084 (PQ): a signal value 0..=1 as luminance in nits.
fn pq_to_nits(e: f32) -> f32 {
    const M1: f64 = 2610.0 / 16384.0;
    const M2: f64 = 2523.0 / 4096.0 * 128.0;
    const C1: f64 = 3424.0 / 4096.0;
    const C2: f64 = 2413.0 / 4096.0 * 32.0;
    const C3: f64 = 2392.0 / 4096.0 * 32.0;
    if !(e > 0.0) {
        return 0.0;
    }
    let p = f64::from(e.min(1.0)).powf(1.0 / M2);
    let num = (p - C1).max(0.0);
    (10000.0 * (num / (C2 - C3 * p)).powf(1.0 / M1)) as f32
}

/// BT.2020 to BT.709 primaries, linear light. Each row sums to 1, so grey
/// stays grey.
const BT2020_TO_BT709: [[f32; 3]; 3] = [
    [1.660_491, -0.587_641, -0.072_850],
    [-0.124_550, 1.132_900, -0.008_349],
    [-0.018_151, -0.100_579, 1.118_730],
];

fn srgb8(linear: f32) -> u8 {
    let v = linear.clamp(0.0, 1.0);
    let e = if v <= 0.003_130_8 {
        12.92 * v
    } else {
        1.055 * v.powf(1.0 / 2.4) - 0.055
    };
    (e * 255.0 + 0.5) as u8
}

/// HDR10 pixels (BT.2020 primaries, PQ, 10-bit codes) as 8-bit sRGB, with
/// `peak_nits` (the display peak the game was told, which it grades up to)
/// as white. A colour brighter than white is dimmed as a whole, so it keeps
/// its hue. Built once a picture: the PQ curve is looked up, not worked out
/// a pixel.
pub(crate) struct Hdr10ToSdr {
    relative: [f32; 1024],
}

impl Hdr10ToSdr {
    pub(crate) fn new(peak_nits: f32) -> Self {
        Self {
            relative: std::array::from_fn(|c| pq_to_nits(c as f32 / 1023.0) / peak_nits),
        }
    }

    pub(crate) fn srgb8(&self, codes: [u16; 3]) -> [u8; 3] {
        let rel = codes.map(|c| self.relative[usize::from(c & 0x3ff)]);
        // The grey part passes through untouched; only the colour on top of it
        // is converted, so a grey pixel stays exactly grey.
        let grey = rel[0].min(rel[1]).min(rel[2]);
        let colour = rel.map(|c| c - grey);
        let mut rgb = BT2020_TO_BT709.map(|row| {
            (grey + row[0] * colour[0] + row[1] * colour[1] + row[2] * colour[2]).max(0.0)
        });
        let brightest = rgb[0].max(rgb[1]).max(rgb[2]);
        if brightest > 1.0 {
            rgb = rgb.map(|c| c / brightest);
        }
        rgb.map(srgb8)
    }
}

/// One HDR10 pixel as 8-bit sRGB, tone mapped to a display peak of `peak_nits`.
#[cfg(test)]
fn hdr10_to_srgb8(codes: [u16; 3], peak_nits: f32) -> [u8; 3] {
    Hdr10ToSdr::new(peak_nits).srgb8(codes)
}

#[cfg(test)]
#[path = "photo_sdr_tests.rs"]
mod tests;
