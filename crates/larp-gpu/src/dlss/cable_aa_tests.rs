use super::{CABLE_AA_BOOST, CABLE_AA_OFF, CABLE_AA_ON, cable_aa_factors, scaled_size};

fn coverage(radius: f64, relative_distance: f64) -> f64 {
    // At unit gain and baseline <= 0.5, the 0.5 * fade floor dominates baseline * fade.
    let t = ((relative_distance - 0.1) / (0.75 - 0.1)).clamp(0.0, 1.0);
    let fade = 1.0 - t * t * (3.0 - 2.0 * t);
    (0.5 * fade).max(radius.min(1.0))
}

fn render_wire(
    radius: f64,
    scale: f64,
    geometry: f64,
    coverage_scale: f64,
    relative_distance: f64,
    old_bias: bool,
) -> (f64, f64) {
    let half_width = radius / scale + 0.5 * (radius * geometry / scale).min(1.0) / geometry;
    let alpha = coverage(radius * coverage_scale / scale, relative_distance);
    let alpha = if old_bias {
        (2.0 * alpha - 0.004).clamp(0.0, 1.0)
    } else {
        alpha
    };
    (half_width, alpha)
}

fn sample_width(half_width: f64, phase: f64, normal: [f64; 2]) -> f64 {
    // Rasterize at subpixel centers over a pixel along the wire's dominant axis.
    // Count covered centers per scanline and project their widths onto the wire normal.
    const SAMPLES: usize = 128;
    const GRID: f64 = 1024.0;
    let [nx, ny] = normal;
    let (across, along) = if nx.abs() >= ny.abs() {
        (nx, ny)
    } else {
        (ny, nx)
    };
    let mut count = 0.0;
    for sample in 0..SAMPLES {
        let offset = (sample as f64 + 0.5) / SAMPLES as f64 - 0.5;
        let center = (phase - along * offset) / across;
        let left = ((center - half_width / across) * GRID - 0.5).ceil();
        let right = ((center + half_width / across) * GRID - 0.5).ceil();
        count += right - left;
    }
    count * across / (SAMPLES as f64 * GRID)
}

#[test]
fn cable_aa_integrated_coverage_matches_native_stock() {
    let diagonal = std::f64::consts::FRAC_1_SQRT_2;
    let normals = [[0.0, 1.0], [1.0, 0.0], [diagonal, -diagonal]];
    for (width, height) in [(1920, 1080), (2560, 1440), (3440, 1440), (3840, 2160)] {
        for ratio in [1.0, 0.77, 2.0 / 3.0, 0.58, 0.5, 1.0 / 3.0] {
            let (_, render_height) = scaled_size(width, height, ratio);
            // Use the real rounded height. The model assumes equal scales on both axes.
            let scale = f64::from(height as f32 / render_height as f32);
            let (enabled_scale, enabled_dither) = cable_aa_factors(CABLE_AA_ON, scale as f32);
            let (disabled_scale, disabled_dither) = cable_aa_factors(CABLE_AA_OFF, scale as f32);
            let (boost_scale, boost_dither) = cable_aa_factors(CABLE_AA_BOOST, scale as f32);
            assert_eq!((enabled_scale, enabled_dither), (scale as f32, 1.0));
            assert_eq!((disabled_scale, disabled_dither), (1.0, 0.0));
            assert_eq!(boost_scale, scale as f32);
            if scale == 1.0 {
                assert_eq!(boost_dither, 1.0);
            } else {
                assert!((0.55..1.0).contains(&boost_dither));
            }
            let enabled_scale = f64::from(enabled_scale);
            let disabled_scale = f64::from(disabled_scale);

            let cases = [
                (disabled_scale, disabled_scale, false), // A: stock at the chosen render scale
                (scale, 1.0, false),                     // B: geometry only
                (scale, scale, false),                   // C: geometry and coverage
                (1.0, 1.0, true),                        // D: stock geometry with old bias
                (scale, scale, true), // E: restored geometry and coverage with old bias
                (enabled_scale, enabled_scale, false), // F: enabled
            ];
            for output_width in [0.1, 0.25, 0.5, 0.75, 1.0, 1.5, 2.0, 2.5, 3.0, 4.0] {
                let radius: f64 = output_width * 0.5;
                for relative_distance in [0.0, 0.425, 0.75] {
                    let native = 2.0
                        * (radius + 0.5 * radius.min(1.0))
                        * coverage(radius, relative_distance);
                    let widths = cases.map(|(geometry, coverage_scale, old_bias)| {
                        let (half_width, alpha) = render_wire(
                            radius, scale, geometry, coverage_scale, relative_distance, old_bias,
                        );
                        let integrated = 2.0 * half_width * scale * alpha;
                        for normal in normals {
                            for phase in [0.0, 0.17, 0.39, 0.5] {
                                let sampled = sample_width(half_width, phase, normal) * scale * alpha;
                                // Each scanline's endpoint rounding contributes at most one subpixel.
                                let tolerance = scale / 1024.0 + 1e-12;
                                assert!((sampled - integrated).abs() <= tolerance,
                                    "{width}x{height} at {ratio}: wire {output_width}, {normal:?}, phase {phase}: {sampled} vs {integrated}");
                            }
                        }
                        integrated
                    });
                    let [a, b, c, d, e, f] = widths;
                    let tolerance = 1e-12;
                    assert!((f - native).abs() <= tolerance);
                    assert!((c - f).abs() <= tolerance);
                    assert!(b <= a + tolerance);
                    assert!(b <= native + tolerance);
                    assert!(d >= a - tolerance);
                    assert!(e >= f - tolerance);
                    if scale == 1.0 {
                        assert!((a - native).abs() <= tolerance);
                    }

                    if output_width == 0.5 && relative_distance == 0.75 {
                        assert!(d > a && e > f);
                        if scale > 1.0 {
                            assert!(a < native && b < native);
                        }
                    }
                    if output_width == 4.0 && ratio == 0.77 {
                        assert!(a > native && b < a);
                    }
                }
            }
        }
    }
}
