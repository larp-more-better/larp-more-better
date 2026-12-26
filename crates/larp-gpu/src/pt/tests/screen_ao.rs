use super::*;

#[test]
#[ignore = "requires shader model 6.6 and a DXR 1.1 adapter"]
fn screen_ao_contact_and_direct_output_match_without_rt_reads() {
    use crate::barriers as br;
    let mut bench = bench();
    let host = bench.host;
    let size = [SIDE; 2];
    let camera = TestCamera {
        eye: [100.0, 200.0, 50.0],
        ..TestCamera::looking([0.0, 1.0, 0.0], TITLE_PLANES, 60.0, 1.0)
    };
    let lens = camera.title_lens(size);
    let [num, mul, add] = lens.depth;
    let depth = bench.picture(DXGI_FORMAT_R32_FLOAT, |x, y| {
        (if is_sky(y * SIDE as usize + x) {
            0.0
        } else {
            (num / (if x < 32 { WALL - 0.35 } else { WALL }) - add) / mul
        })
        .to_le_bytes()
        .to_vec()
    });
    let normals = bench.picture(DXGI_FORMAT_R8G8B8A8_UNORM, |_, _| vec![0xAB, 0, 8, 0]);
    let light = bench.picture(DXGI_FORMAT_R9G9B9E5_SHAREDEXP, |_, _| {
        shared_exponent([256; 3], 16).to_vec()
    });
    let reads = [
        Source::new(&depth, gpu::depth_view, size).unwrap(),
        Source {
            resource: &normals,
            format: DXGI_FORMAT_R8G8B8A8_UNORM,
        },
        Source {
            resource: &light,
            format: DXGI_FORMAT_R9G9B9E5_SHAREDEXP,
        },
    ];

    let lane = Lane::Indirect;
    let pass = gpu::make_pass(&host.device, super::super::screen_ao::CODE).unwrap();
    let out = make_uav_target(&host.device, size, lane.format());
    let params = Params::default();
    let mut reference = Vec::new();
    for direct in [false, true] {
        if direct {
            bench.list = host.new_list().unwrap();
            bench.list.mark_work();
        }
        let list = &bench.list;
        let run = || {
            super::super::screen_ao::dispatch(
                list,
                Frame {
                    bound: STOCK_HITS,
                    index: u32::from(direct),
                    standalone: Some(NearSphere::of_live(Some(250.0))),
                    ..frame(lane, lens, size, &params)
                },
                reads,
                &pass,
            )
            .unwrap()
        };
        let actual = if direct {
            // The test creates and reads back with legacy barriers. Cross
            // through COMMON on both sides of the enhanced lighting scope.
            let common = D3D12_RESOURCE_STATE_COMMON;
            let [enter, leave] =
                br::around(&out, [0, 1, 0, 1, 0, 1], 0, br::ACCESS_SHADER_RESOURCE);
            unsafe {
                list.list()
                    .ResourceBarrier(&[crate::host::transition(&out, gpu::READ, common)])
            };
            br::record_textures7_q(list.list7(), &[enter], false);
            let (actual, used) =
                crate::rrdecode::frontdoor::test_direct_output(&out, lane.format(), run);
            assert!(used && actual == out);
            br::record_textures7_q(list.list7(), &[leave], false);
            unsafe {
                list.list()
                    .ResourceBarrier(&[crate::host::transition(&out, common, gpu::READ)])
            };
            actual
        } else {
            run()
        };
        assert!(!list.waits_for_builds()[0]);
        let pixels = read_back_sized(&mut bench, &actual, size, lane.format());
        let errors = debug_errors(&host.device);
        assert!(errors.is_empty(), "{errors:#?}");
        if direct {
            assert!(reference == pixels);
        } else {
            reference = pixels;
        }
    }

    // White indirect light can only darken near the step. Sky, far
    // planar pixels and alpha must be preserved.
    let mut changed = 0;
    for (i, pixel) in reference.chunks_exact(8).enumerate() {
        let channel = |k: usize| u16::from_le_bytes([pixel[k], pixel[k + 1]]);
        assert_eq!(channel(6), 0x3c00);
        for k in [0, 2, 4] {
            assert!(channel(k) <= 0x3c00);
        }
        if channel(0) < 0x3c00 {
            assert!(!is_sky(i) && (32..=40).contains(&(i % 64)));
            changed += 1;
        }
    }
    assert!(changed > 0);
}
