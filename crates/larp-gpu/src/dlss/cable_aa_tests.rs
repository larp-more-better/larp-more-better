use super::{cable_aa_scale, scaled_size};

/// Output lines per line of the 1280-line picture the title measures a wire's radius in (its
/// width gain is 640 at every render height). A strip is as wide a part of an upscaled picture as
/// of a native one, its padding of at most half of one of those lines a side with it.
fn unit(output_height: i32) -> f64 {
    f64::from(output_height) / 1280.0
}

/// A strip's width in output pixels, for a wire of `radius` output pixels. `scale` is what the
/// projected radius is multiplied by before the padding, and divided by after.
fn strip(radius: f64, unit: f64, scale: f64) -> f64 {
    2.0 * (radius + 0.5 * (radius * scale / unit).min(1.0) * unit / scale)
}

/// The alpha of a wire: its diameter in the pixels the title counts, or the floor of near ones.
fn coverage(diameter: f64, relative_distance: f64) -> f64 {
    // At unit gain and baseline <= 0.5, the 0.5 * fade floor dominates baseline * fade.
    let t = ((relative_distance - 0.1) / (0.75 - 0.1)).clamp(0.0, 1.0);
    let fade = 1.0 - t * t * (3.0 - 2.0 * t);
    (0.5 * fade).max(diameter.min(1.0))
}

#[test]
fn cable_aa_gives_every_wire_its_native_width_and_coverage() {
    for (width, height) in [(1920, 1080), (2560, 1440), (3440, 1440), (3840, 2160)] {
        let unit = unit(height);
        for ratio in [1.0, 0.77, 2.0 / 3.0, 0.58, 0.5, 1.0 / 3.0] {
            // The real, rounded render height.
            let (_, render_height) = scaled_size(width, height, ratio);
            let upscale = height as f32 / render_height as f32;
            let [off, on] = [false, true].map(|enabled| f64::from(cable_aa_scale(enabled, upscale)));
            let upscale = f64::from(upscale);
            assert_eq!((off, on), (1.0, upscale));

            for diameter in [0.1, 0.25, 0.5, 0.75, 1.0, 1.5, 2.0, 2.5, 3.0, 4.0] {
                let radius = 0.5 * diameter;
                for distance in [0.0, 0.425, 0.75] {
                    let what = format!("{width}x{height} at {ratio}: wire {diameter}, distance {distance}");
                    // The title counts the diameter in render pixels.
                    let alpha = |scale: f64| coverage(diameter / upscale * scale, distance);
                    let native = coverage(diameter, distance);
                    assert!((alpha(on) - native).abs() < 1e-12, "{what}");
                    // Off, a wire thinner than a render pixel fades too early, down to the floor.
                    let floor = coverage(0.0, distance);
                    let faded = diameter < upscale && native > floor && upscale > 1.0;
                    assert_eq!(alpha(off) < native - 1e-6, faded, "{what}");
                }
                // The width is native without a scale; one would thin every wire whose padding it
                // ends early, and change no other.
                let thinned = strip(radius, unit, upscale) < strip(radius, unit, 1.0) - 1e-6;
                assert_eq!(thinned, upscale > 1.0 && radius > unit / upscale, "{height} at {ratio}: {diameter}");
            }
        }
    }
}
