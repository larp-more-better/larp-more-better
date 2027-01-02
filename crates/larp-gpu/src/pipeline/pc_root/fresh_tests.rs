//! Exercise the real pipeline builder and packet recorder with the existing
//! SM 6.6 identity fixtures. No shader-side variation is needed for fresh b4.
#![cfg(feature = "runtime-shader-compiler")]

use super::{check_pc_bindless_admission, fresh_constants, fresh_pc_blob, recording_pc_root, universal_pc_root_blob};
use crate::descriptor::host::rig::{Elements, TitleWorld, in_child_with, title_buffer, write_title};
use crate::hostmem::Pool;
use crate::pipeline::host::{GraphicsState, HostPipeline};
use crate::pipeline::shader;
use windows::Win32::Graphics::Direct3D12::D3D12_RANGE;
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_R32_UINT, DXGI_FORMAT_R32G32B32A32_FLOAT};

const CS: &[u8] = include_bytes!("../../../../larp-shader/tests/pc-fixtures/identity-heap-cs.dxbc");
const VS: &[u8] = include_bytes!("../../../../larp-shader/tests/pc-fixtures/identity-heap-vs.dxbc");
const PS: &[u8] = include_bytes!("../../../../larp-shader/tests/pc-fixtures/identity-heap-ps.dxbc");

#[test]
fn fresh_b4_switches_are_independent() {
    // Each child has its own process-wide mode cache. Exercise both mixed
    // configurations and ensure the shader ABI stays canonical in every mode.
    let test = "pipeline::pc_root::fresh_tests::fresh_b4_switches_are_independent";
    for (graphics, compute) in [("0", "0"), ("1", "0"), ("0", "1"), ("1", "1")] {
        let flags = [("LARP_FRESH_WORDS", graphics), ("LARP_FRESH_COMPUTE", compute)];
        if in_child_with(test, &flags).is_none() {
            let enabled = |name| std::env::var(name).as_deref() == Ok("1");
            assert_eq!(fresh_constants(false), enabled("LARP_FRESH_WORDS"));
            assert_eq!(fresh_constants(true), enabled("LARP_FRESH_COMPUTE"));
            assert_eq!(universal_pc_root_blob(), larp_shader::emit::universal_pc_root_blob());
            return;
        }
    }
}

#[test]
fn fresh_b4_preserves_pc_shaders_and_dispatch_inputs() {
    // The switches and binding mode are cached for the lifetime of the process.
    let test = "pipeline::pc_root::fresh_tests::fresh_b4_preserves_pc_shaders_and_dispatch_inputs";
    if let Some(log) = in_child_with(test, &[("LARP_FRESH_WORDS", "1"), ("LARP_FRESH_COMPUTE", "1")]) {
        for line in log.lines().filter(|line| line.contains("SM 6.6")) {
            println!("{line}");
        }
        return;
    }
    assert!(fresh_constants(false) && fresh_constants(true));
    assert_ne!(fresh_pc_blob().unwrap(), universal_pc_root_blob());
    let world = TitleWorld::new(64, 16, 7);
    let host = crate::host::host().expect("D3D12 device");
    if let Err(why) = check_pc_bindless_admission(&host.device) {
        assert!(std::env::var_os("LARP_TEST_REQUIRE_GPU").is_none(), "{why:?}");
        println!("SKIP SM 6.6: {why:?}");
        return;
    }
    crate::shader_replace::open().unwrap();
    world.heap.host().expect("identity descriptor heap");
    let cs = HostPipeline::new(&[shader("compute", CS)], None, false).expect("PC compute pipeline");
    let target = GraphicsState::single_target(DXGI_FORMAT_R32G32B32A32_FLOAT);
    let gfx = HostPipeline::new(&[shader("vertex", VS), shader("pixel", PS)], Some(&target), false)
        .expect("PC graphics pipeline");
    for pipeline in [&cs, &gfx] {
        assert!(pipeline.is_pc_bindless());
        assert_eq!(pipeline.root, recording_pc_root(&host.device, pipeline.compute).unwrap());
    }

    // Pick distinct typed and structured descriptors and a separate output
    // for each dispatch. Both are recorded before either is submitted.
    let out = title_buffer(2);
    let addresses = [out + 0x40, out + 0x84];
    let mut expected = Vec::new();
    let packets = [(world.memory, 20, 40, 0x11), (title_buffer(3), 68, 42, 0x22)];
    for ((base, table, picked, seed), dst) in packets.into_iter().zip(addresses) {
        let [a, b, c, d, e, f] = [10, 11, 12, 13, 14, 15].map(|tag| (tag << 28) | seed);
        expected.extend([a + 1, b, c, d, e, f]);
        for (index, offset, word) in [(table + 1, 0x100, a), (picked, 0x200, c)] {
            let at = base + offset;
            write_title(at, &[word; 16]);
            world.buffer(world.handle(index), false, at, 16, Elements::Typed { format: DXGI_FORMAT_R32_UINT.0 as u32, bytes: 4 });
        }
        for (index, offset, word) in [(table + 2, 0x1800, b), (picked + 1, 0x67fc, d)] {
            let at = base + offset;
            write_title(at, &[word; 2044]);
            world.buffer(world.handle(index), false, at, 4, Elements::Structured { stride: 2044 });
        }
        write_title(base + 0x310, &[!e, e, !f, f]);
        world.constants(world.handle(table), base + 0x310, 16);
        world.buffer(world.handle(table + 3), true, dst, 6, Elements::Raw);
    }
    let list = host.new_list().unwrap();
    let mut state = Box::<crate::draw::State>::default();
    let heap: &crate::descriptor::Heap = &world.heap;
    state.set_heaps(&[std::ptr::from_ref(heap).cast_mut().cast()]);
    for (_, table, picked, _) in packets {
        state.set_constants(true, 1, &[picked, picked + 1], 0);
        state.set_table(true, 2, world.handle(table));
        assert!(state.bind(&list, &cs, true));
        // SAFETY: the production bind set this pipeline's root and inputs.
        unsafe { list.list().Dispatch(1, 1, 1) };
    }
    list.mark_work();
    list.close();
    host.execute(&[&list]);

    let copies = host.new_list().unwrap();
    let readback = host.read_back_buffer(Pool::ReadBack, 48).unwrap();
    for (index, at) in addresses.into_iter().enumerate() {
        let shadow = crate::shadow::find(at, 24).unwrap();
        // SAFETY: the completed dispatch wrote six words inside this shadow.
        unsafe { copies.list().CopyBufferRegion(&readback, index as u64 * 24, &shadow.buffer, shadow.buffer_offset(at), 24) };
    }
    copies.mark_work();
    copies.close();
    host.execute(&[&copies]);
    let mut data = std::ptr::null_mut();
    // SAFETY: execute waits for the copies. Copy the twelve words before unmapping.
    let actual = unsafe {
        readback.Map(0, Some(&D3D12_RANGE { Begin: 0, End: 48 }), Some(&mut data)).unwrap();
        let words = std::slice::from_raw_parts(data.cast::<u32>(), 12).to_vec();
        readback.Unmap(0, Some(&D3D12_RANGE::default()));
        words
    };
    assert_eq!(actual, expected);
    if std::env::var_os("LARP_TEST_REQUIRE_DEBUG_LAYER").is_some() {
        assert!(host.debug_layer(), "requested D3D12 debug layer is unavailable");
    }
    assert_eq!(host.log_messages(), None, "D3D12 debug messages");
    println!("PASS SM 6.6 fresh b4 graphics and compute pipelines, two distinct GPU results");
}
