use super::*;

const BT2408_REFERENCE_WHITE_NITS: f64 = 203.0;

const M1: f64 = 2610.0 / 16384.0;
const M2: f64 = 2523.0 / 4096.0 * 128.0;
const C1: f64 = 3424.0 / 4096.0;
const C2: f64 = 2413.0 / 4096.0 * 32.0;
const C3: f64 = 2392.0 / 4096.0 * 32.0;

fn nits_to_pq(nits: f64) -> f64 {
    let y = (nits / 10000.0).max(0.0).powf(M1);
    ((C1 + C2 * y) / (1.0 + C3 * y)).powf(M2)
}

fn nits_to_code(nits: f64) -> u16 {
    (nits_to_pq(nits) * 1023.0).round() as u16
}

fn srgb_oetf(l: f64) -> f64 {
    if l <= 0.0031308 {
        12.92 * l
    } else {
        1.055 * l.powf(1.0 / 2.4) - 0.055
    }
}

fn texel(r: u32, g: u32, b: u32, a: u32) -> [u8; 4] {
    (r | (g << 10) | (b << 20) | (a << 30)).to_le_bytes()
}

#[test]
fn rgb10_codes_extracts_each_ten_bit_field() {
    assert_eq!(rgb10_codes(&texel(1, 2, 3, 0)), [1, 2, 3]);
    assert_eq!(rgb10_codes(&texel(1023, 0, 0, 0)), [1023, 0, 0]);
    assert_eq!(rgb10_codes(&texel(0, 1023, 0, 0)), [0, 1023, 0]);
    assert_eq!(rgb10_codes(&texel(0, 0, 1023, 0)), [0, 0, 1023]);
    assert_eq!(rgb10_codes(&texel(512, 300, 77, 0)), [512, 300, 77]);
}

#[test]
fn rgb10_codes_alpha_bits_do_not_leak_into_blue() {
    assert_eq!(rgb10_codes(&texel(5, 6, 7, 3)), [5, 6, 7]);
    assert_eq!(rgb10_codes(&texel(0, 0, 0, 3)), [0, 0, 0]);
}

#[test]
fn rgb10_codes_all_ones_is_full_scale() {
    assert_eq!(rgb10_codes(&[0xFF; 4]), [1023, 1023, 1023]);
}

#[test]
fn pq_zero_signal_is_zero_nits() {
    assert_eq!(pq_to_nits(0.0), 0.0);
}

#[test]
fn pq_full_signal_is_ten_thousand_nits() {
    assert!(
        (pq_to_nits(1.0) - 10000.0).abs() <= 0.5,
        "{}",
        pq_to_nits(1.0)
    );
}

#[test]
fn pq_is_strictly_increasing() {
    let mut prev = pq_to_nits(0.0);
    for i in 1..=1023 {
        let v = pq_to_nits(i as f32 / 1023.0);
        assert!(v > prev, "signal {i}/1023: {v} <= {prev}");
        prev = v;
    }
}

#[test]
fn pq_reference_point_half_signal_is_about_100_nits() {
    let v = pq_to_nits(0.5081);
    assert!((v - 100.0).abs() <= 1.0, "{v}");
}

#[test]
fn pq_matches_inverse_formula_round_trip() {
    for nits in [0.1, 1.0, 18.0, 100.0, 203.0, 1000.0, 4000.0] {
        let v = pq_to_nits(nits_to_pq(nits) as f32) as f64;
        assert!((v - nits).abs() <= nits * 0.001 + 0.01, "{nits} -> {v}");
    }
}

#[test]
fn pq_negative_signal_is_zero_not_nan() {
    let v = pq_to_nits(-0.1);
    assert!(!v.is_nan());
    assert_eq!(v, 0.0);
}

const PEAKS: [f32; 4] = [600.0, 1000.0, 1499.0, 4000.0];

fn grey(nits: f64, peak: f32) -> u8 {
    let c = nits_to_code(nits);
    let [r, g, b] = hdr10_to_srgb8([c, c, c], peak);
    assert!(r == g && g == b, "{nits} nits peak {peak}: {:?}", [r, g, b]);
    r
}

#[test]
fn black_stays_black_for_any_peak() {
    for peak in PEAKS {
        assert_eq!(hdr10_to_srgb8([0, 0, 0], peak), [0, 0, 0], "peak {peak}");
    }
}

#[test]
fn neutral_input_gives_neutral_output() {
    for peak in PEAKS {
        for c in (0..=1023).step_by(31) {
            let [r, g, b] = hdr10_to_srgb8([c, c, c], peak);
            assert!(r == g && g == b, "code {c} peak {peak}: {:?}", [r, g, b]);
        }
    }
}

#[test]
fn increasing_neutral_code_never_decreases_output() {
    for peak in PEAKS {
        let mut prev = hdr10_to_srgb8([0, 0, 0], peak);
        for c in 1..=1023 {
            let cur = hdr10_to_srgb8([c, c, c], peak);
            for ch in 0..3 {
                assert!(cur[ch] >= prev[ch], "code {c} peak {peak}: {cur:?} < {prev:?}");
            }
            prev = cur;
        }
    }
}

#[test]
fn below_the_peak_does_not_clip() {
    for peak in PEAKS {
        let out = grey(0.9 * peak as f64, peak);
        assert!(out < 255, "0.9 x peak {peak} clipped to {out}");
    }
}

#[test]
fn the_peak_itself_is_near_white() {
    for peak in PEAKS {
        let out = grey(peak as f64, peak);
        assert!(out >= 250, "peak {peak} gave {out}");
    }
}

#[test]
fn above_the_peak_is_full_white() {
    for peak in PEAKS {
        assert_eq!(hdr10_to_srgb8([1023, 1023, 1023], peak), [255, 255, 255], "peak {peak}");
    }
}

#[test]
fn sunlit_pavement_under_a_1499_nit_peak_keeps_detail() {
    let pavement = grey(450.0, 1499.0);
    let brighter = grey(1200.0, 1499.0);
    assert!(pavement < 255, "450 nits clipped to {pavement}");
    assert!(pavement < brighter, "450 nits {pavement} vs 1200 nits {brighter}");
}

#[test]
fn mid_grey_of_reference_white_stays_below_half_brightness() {
    let half = (srgb_oetf(0.5) * 255.0).round() as u8;
    let out = grey(0.18 * BT2408_REFERENCE_WHITE_NITS, 1499.0);
    assert!(out > 0, "mid grey went black");
    assert!(out < half, "mid grey {out} not below sRGB(0.5) = {half}");
}

#[test]
fn brighter_peak_never_brightens_the_same_input() {
    for nits in [1.0, 18.0, 36.5, 100.0, 200.0, 450.0, 1000.0] {
        let mut prev = 255;
        for peak in PEAKS {
            let out = grey(nits, peak);
            assert!(out <= prev, "{nits} nits: peak {peak} gave {out} > {prev}");
            prev = out;
        }
    }
}

#[test]
fn brighter_peak_darkens_a_mid_input() {
    let dim = grey(200.0, 600.0);
    let bright = grey(200.0, 1499.0);
    assert!(bright < dim, "200 nits: peak 1499 {bright} vs peak 600 {dim}");
}

#[test]
fn saturated_bt2020_red_maps_to_red_without_wrap() {
    for peak in [600.0, 1000.0, 1499.0] {
        let c = nits_to_code(peak);
        let [r, g, b] = hdr10_to_srgb8([c, 0, 0], peak as f32);
        assert!(r > g && r > b, "peak {peak}: {:?}", [r, g, b]);
        assert!(g <= 40 && b <= 40, "peak {peak}: {:?}", [r, g, b]);
    }
    let [r, g, b] = hdr10_to_srgb8([1023, 0, 0], 1000.0);
    assert!(r > g && r > b && g <= 40 && b <= 40, "{:?}", [r, g, b]);
}

#[test]
fn bright_orange_keeps_hue_order_under_compression() {
    let codes = [
        nits_to_code(1000.0),
        nits_to_code(400.0),
        nits_to_code(100.0),
    ];
    assert!(codes[0] > codes[1] && codes[1] > codes[2]);
    let [r, g, b] = hdr10_to_srgb8(codes, 600.0);
    assert!(r >= g && g >= b, "{:?}", [r, g, b]);
}

#[test]
fn coarse_grid_never_panics() {
    let steps: Vec<u16> = (0..=1023)
        .step_by(64)
        .chain(std::iter::once(1023))
        .collect();
    for peak in PEAKS {
        for &r in &steps {
            for &g in &steps {
                for &b in &steps {
                    let _ = hdr10_to_srgb8([r, g, b], peak);
                }
            }
        }
    }
}
