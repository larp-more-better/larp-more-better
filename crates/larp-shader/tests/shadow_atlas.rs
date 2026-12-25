//! All nine local shadow-atlas programs keep the title's `class << 6 | value` layout: no rule of
//! ours rewrites one of them alone.

use std::path::Path;

#[test]
fn no_rule_moves_a_shadow_atlas_program_off_the_titles_layout() {
    assert!(larp_shader::emit::shadow_atlas_layout_hashes().is_empty());
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("src/emit/by_hash/code.rs");
    let rules = std::fs::read_to_string(path).unwrap();
    for (hash, fnv) in [("e6ac855a4cddb16d", "0x342a_9848_c7dc_1377"), ("eb9a057a81d18c42", "0x40c3_10aa_bce1_82f4")] {
        assert!(!rules.contains(fnv), "{hash} has a code rule");
    }
}

#[test]
#[ignore = "requires LARP_DETERMINISM_CORPUS with the seven shadow-atlas .dxbc containers"]
fn corpus_shadow_atlas_shaders_match_anchored_writer_and_reader_counts() {
    let dir = Path::new(
        std::env::var_os("LARP_DETERMINISM_CORPUS")
            .expect("LARP_DETERMINISM_CORPUS must be set")
            .as_os_str(),
    )
    .to_path_buf();
    let expected: &[(u64, usize, usize)] = &[
        (0x002e_93a6_cc2a_a355, 2, 2),
        (0x07c9_3bfb_77fe_cebb, 1, 1),
        (0x0e64_f14f_ae06_0d04, 4, 4),
        (0x96cc_b14e_f981_fd85, 4, 8),
        (0xdbdb_f362_9872_7135, 2, 2),
        (0xb1eb_5db3_61c1_0621, 2, 9),
        (0xc078_2359_1d4c_66c0, 2, 9),
    ];
    larp_shader::emit::set_host_max_wave(32);
    for &(hash, exp_writers, exp_readers) in expected {
        let raw = std::fs::read(dir.join(format!("{hash:016x}.dxbc"))).unwrap();
        let c = larp_shader::Container::parse(&raw).unwrap();
        let dxil_part = c.part(larp_shader::FourCC::DXIL).unwrap().data;
        let native = larp_shader::native::native_programs(dxil_part)
            .unwrap()
            .into_iter()
            .next()
            .unwrap();
        let insts = larp_shader::gfx10::decode(&native.code).unwrap();
        let mut writers = 0usize;
        let mut readers = 0usize;
        for (i, inst) in insts.iter().enumerate() {
            let t = inst.text(false);
            if t.starts_with("v_lshl_or_b32") && t.contains(", 6,") {
                writers += 1;
            }
            if t.starts_with("v_and_b32") && t.contains(", 63,") {
                if let Some(nxt) = insts.get(i + 1) {
                    let nt = nxt.text(false);
                    if nt.starts_with("v_bfe_u32") && nt.contains(", 6, 2") {
                        readers += 1;
                    }
                }
            }
        }
        assert_eq!(writers, exp_writers, "writer pack count mismatch for {hash:016x}");
        assert_eq!(readers, exp_readers, "reader unpack count mismatch for {hash:016x}");
        let translated = larp_shader::emit::translate(&raw)
            .unwrap_or_else(|e| panic!("shadow-atlas shader {hash:016x} failed to translate: {e}"));
        assert!(!translated.dxil.is_empty());
    }
}
