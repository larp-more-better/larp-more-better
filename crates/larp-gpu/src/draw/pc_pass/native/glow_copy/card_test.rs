// SPDX-License-Identifier: GPL-3.0-or-later
use super::*;
use crate::descriptor::host::rig::{TitleWorld, in_child_with};
use crate::mini_pix::OpKind;
use crate::{hostmem::Pool, wcdemand, wcheap};

#[test]
fn gpu_snapshot_41_survives_another_write_and_rejects_retired_owner() {
    let name = "draw::pc_pass::native::glow_copy::card::tests::gpu_snapshot_41_survives_another_write_and_rejects_retired_owner";
    if let Some(output) = in_child_with(
        name,
        &[("LARP_TEST_REQUIRE_GPU", "1"), ("LARP_GLOW_COPY", "1")],
    ) {
        assert!(output.contains("verified GPU snapshots"), "{output}");
        println!("{output}");
        return;
    }
    let world = TitleWorld::new(64, 16, 7);
    let host = crate::host::host().unwrap();
    crate::shader_replace::open().unwrap();
    let code =
        include_bytes!("../../../../../../larp-shader/tests/pc-fixtures/identity-heap-cs.dxbc");
    let pipeline =
        HostPipeline::new(&[crate::pipeline::shader("compute", code)], None, false).unwrap();
    let heap = world.heap.host().unwrap();
    let pc = heap.identity().unwrap();
    let list = host.new_list().unwrap();
    let pass = Pass {
        list: &list,
        host: heap,
        pc,
        pipeline: &pipeline,
        meta: pipeline.pc_meta().unwrap(),
        compute: false,
    };
    let mut rec = Box::<PcRecorder>::default();
    rec.begin(&list, pc);

    // Register the same buffer class as a GPU-writable title allocation.
    // The title memory itself remains sparse and cannot feed the snapshot.
    let wc = wcdemand::lazy_taken_tests::TestWcHeap::new(16);
    crate::regions::reserved(wc.base, 16 * 4096, 0x2000_3000, 0x283, 0x2404, false);
    let (start, len) = (wc.page(4), 4 * 4096);
    let key = 0x41_ca4d;
    {
        let _scope = wcdemand::enter_create_scope();
        let res = wcheap::Resource {
            mem_flags: 0x05,
            bind: 0x80,
            memory: start,
            len,
        };
        wcheap::creating(res.bind, res.mem_flags, true, false);
        let alloc = wcdemand::arm_alloc_defer(len);
        assert!(wcdemand::allocated(wc.allocator, start, len));
        alloc.returned(start);
        crate::shadow::register(key, start as u64, len as u64);
        assert!(wcdemand::creation_committed());
        wcheap::created(res, false);
        wcheap::create_ended(true);
    }
    let address = start as u64 + 0x314;
    let owner = crate::shadow::find(address, LEN).unwrap();
    assert!(std::sync::Arc::ptr_eq(
        &owner,
        &crate::shadow::taken_for_snapshot(address, LEN).unwrap()
    ));
    assert!(crate::shadow::taken_for_snapshot((start + len - 4) as u64, LEN).is_none());
    assert!(crate::shadow::taken_for_snapshot(world.memory, LEN).is_none());
    let write = |words: [u32; 4]| {
        let (upload, data) = host.upload_buffer(Pool::Bind, LEN).unwrap();
        // SAFETY: the upload and source each cover the four dwords.
        unsafe {
            std::ptr::copy_nonoverlapping(words.as_ptr().cast::<u8>(), data, LEN as usize);
            list.list().CopyBufferRegion(
                &owner.buffer,
                owner.buffer_offset(address),
                &upload,
                0,
                LEN,
            );
        }
        list.keep(&upload);
        list.mark_work();
    };
    let values = [[0x0102_0304, 0xffff_ffff, 0, 0x4040_4141], [41, 42, 43, 44]];
    let mut cards = Vec::new();
    for words in values {
        write(words);
        let ops = crate::mini_pix::list_ops_during(list.id(), || {
            cards.push(Card::capture(&pass, Head::default(), address).unwrap());
        });
        let sizes: Vec<_> = ops
            .iter()
            .filter_map(|op| match op {
                OpKind::Copy { len, .. } => Some(*len),
                _ => None,
            })
            .collect();
        assert_eq!(sizes, [LEN, ROOM - LEN]);
        for site in ["card_copy_before", "card_copy_after"] {
            assert!(
                ops.iter()
                    .any(|op| matches!(op, OpKind::Barrier { site: s, .. } if *s == site))
            );
        }
        let card = cards.last_mut().unwrap();
        assert_eq!(card.gpu() % ROOM, 0);
        rec.slots.unread_words = SIDE_STRIDE | SIDE_SHIFT;
        let view = card.raw(&pass, &mut rec, 4).unwrap();
        assert_eq!((view.raw_bias, view.byte_length, view.stride), (0, 16, 4));
        rec.slots.unread_words = 0;
        assert_eq!(card.raw(&pass, &mut rec, 4).unwrap().id, view.id);
        assert_eq!(pc.mapped_side_words(view.id), Some([0, 1]));
        card.bound(&list, [5120, 2880]);
    }
    assert_ne!(cards[0].gpu(), cards[1].gpu());
    assert_ne!(cards[0].raw.unwrap().id, cards[1].raw.unwrap().id);
    list.close();
    host.execute(&[&list]);
    let read = host.new_list().unwrap();
    let back = host.read_back_buffer(Pool::ReadBack, ROOM * 2).unwrap();
    for (n, card) in cards.iter().enumerate() {
        // SAFETY: each list allocation covers ROOM bytes, readback covers both.
        unsafe {
            read.list()
                .CopyBufferRegion(&back, n as u64 * ROOM, &card.buffer, card.offset, ROOM)
        };
    }
    read.mark_work();
    read.close();
    host.execute(&[&read]);
    let mut ptr = std::ptr::null_mut();
    // SAFETY: above copy completed before the CPU reads the mapped data.
    unsafe {
        back.Map(0, None, Some(&mut ptr)).unwrap();
        let result = std::slice::from_raw_parts(ptr.cast::<u32>(), (ROOM * 2 / 4) as usize);
        for (page, expected) in result.chunks_exact(64).zip(values) {
            assert_eq!(page[..4], expected);
            assert!(page[4..].iter().all(|&x| x == 0));
        }
        back.Unmap(0, None);
    }
    assert!(cards[0].valid(address));
    crate::shadow::unregister(key, start as u64);
    wcheap::released(start, 1);
    assert!(!cards[0].valid(address));
    wcdemand::freeing(wc.allocator, start);
    if std::env::var_os("LARP_TEST_REQUIRE_DEBUG_LAYER").is_some() {
        assert!(host.debug_layer(), "requested D3D12 debug layer is unavailable");
    }
    assert_eq!(host.log_messages(), None);
    println!("verified GPU snapshots, raw descriptors, padding, barriers and retirement");
}
