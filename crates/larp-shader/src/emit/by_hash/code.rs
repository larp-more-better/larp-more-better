// The entries of `by_hash::CODE`: data only, read by the code there (which says what
// an entry means); not part of the translator's identity (`crate::sources`): each
// program's cache key takes what applies to it (`crate::emit::rules_for`).
//
// Policy: every entry below is a minimal original interoperability patch (no unchanged
// surrounding title instruction words are copied into this table).
{
// Surgical 1-2 word patches for PS_PedTexturedCutOutTint_Zero's POPS entry across its ten
// builds: decode collision wave id 1 (packer 0, wave 1, no overlapped wave) and substitute
// 1 for `src_pops_exiting_wave_id`, while leaving every surrounding title instruction untouched.
const POPS_PACKER_ZERO: &[u32] = &[
    0xBE81_0380, // +0x00 s_mov_b32 s1, 0 (replaces s_bfe_u32 s1, s18, 28, 2)
    0xBF80_0000, // +0x04 s_nop 0 (replaces the s_bfe_u32 literal)
];
const POPS_WAVE_ID_ONE: &[u32] = &[
    0xBE82_0381, // +0x10 s_mov_b32 s2, 1 (replaces s_bfe_u32 s2, s18, 0, 10)
    0xBF80_0000, // +0x14 s_nop 0 (replaces the s_bfe_u32 literal)
];
const POPS_OVERLAP_ID_ZERO: &[u32] = &[
    0xBE85_0380, // +0x28 s_mov_b32 s5, 0 (replaces s_bfe_u32 s5, s18, 16, 10)
    0xBF80_0000, // +0x2c s_nop 0 (replaces the s_bfe_u32 literal)
];
const POPS_NO_OVERLAP: &[u32] = &[
    0xBE80_0380, // +0x34 s_mov_b32 s0, 0 (replaces s_lshr_b32 s0, s18, 31)
];
const POPS_EXIT_ID_S2: &[u32] = &[
    0x8102_0481, // +0x58 s_add_i32 s2, 1, s4 (1 for src_pops_exiting_wave_id)
];
const POPS_EXIT_ID_S0: &[u32] = &[
    0x8100_0481, // +0x88 s_add_i32 s0, 1, s4 (1 for src_pops_exiting_wave_id)
];
&[
    // CS_DefragHeap_ComputeRelocations: thread groups of 128, two console waves, LDS.
    // Replaces the cross-lane 64-wide scan (0xcc..0x5dc) with an original hand-written
    // single-lane walk (thread 0 for wave 0, thread 64 for wave 1) in `defrag_scan.rs`
    // so wave32 hosts run the exact same heap scan without cross-wave barriers.
    // The program 02384a60fda6f2d0.
    Code {
        len: 2880,
        fnv: 0xbb0a_7864_d480_5479,
        from: 0xcc,
        to: 0x5dc,
        every_host: false,
        words: DEFRAG_SCAN,
    },
    // The same program in another build, 22338086ea4c5364.
    Code {
        len: 2880,
        fnv: 0xd18d_1f34_9527_02ae,
        from: 0xcc,
        to: 0x5dc,
        every_host: false,
        words: DEFRAG_SCAN,
    },
    // CalcChunkOffsets (792af18f4ca4c474): writes (x, 0, 0, 0) as an indirect mesh dispatch
    // record, which executes x * 0 * 0 groups on D3D12. Patch the y/z moves to 1 so the
    // record is (x, 1, 1, 0).
    Code {
        len: 768,
        fnv: 0x89a2_528d_b866_59d0,
        from: 0x1c4,
        to: 0x1cc,
        every_host: true,
        words: &[
            0x7E0A_0281, // 1c4 v_mov_b32 v5, 1
            0x7E0C_0281, // 1c8 v_mov_b32 v6, 1
        ],
    },
    // PS_PedTexturedCutOutTint_Zero (ten builds): primitive-ordered pixel shading entry.
    // The host enforces ordering via rasterizer-ordered views (`by_hash::ORDERED_VIEWS`)
    // rather than console POPS collision wave IDs (`s18`) and `src_pops_exiting_wave_id`.
    // Each build receives only the 6 surgical 1-2 word patches (9 modified words total).
    // 8c5ae9ea0f2158eb (len 12544, base 0x2d3c)
    Code { len: 12544, fnv: 0xc0b5_fee4_8189_eac6, from: 0x2d3c, to: 0x2d44, every_host: true, words: POPS_PACKER_ZERO },
    Code { len: 12544, fnv: 0xc0b5_fee4_8189_eac6, from: 0x2d4c, to: 0x2d54, every_host: true, words: POPS_WAVE_ID_ONE },
    Code { len: 12544, fnv: 0xc0b5_fee4_8189_eac6, from: 0x2d64, to: 0x2d6c, every_host: true, words: POPS_OVERLAP_ID_ZERO },
    Code { len: 12544, fnv: 0xc0b5_fee4_8189_eac6, from: 0x2d70, to: 0x2d74, every_host: true, words: POPS_NO_OVERLAP },
    Code { len: 12544, fnv: 0xc0b5_fee4_8189_eac6, from: 0x2d94, to: 0x2d98, every_host: true, words: POPS_EXIT_ID_S2 },
    Code { len: 12544, fnv: 0xc0b5_fee4_8189_eac6, from: 0x2dc4, to: 0x2dc8, every_host: true, words: POPS_EXIT_ID_S0 },
    // a76619e2dcb45652 (len 12544, base 0x2d3c)
    Code { len: 12544, fnv: 0x0d3d_a701_c314_2bfc, from: 0x2d3c, to: 0x2d44, every_host: true, words: POPS_PACKER_ZERO },
    Code { len: 12544, fnv: 0x0d3d_a701_c314_2bfc, from: 0x2d4c, to: 0x2d54, every_host: true, words: POPS_WAVE_ID_ONE },
    Code { len: 12544, fnv: 0x0d3d_a701_c314_2bfc, from: 0x2d64, to: 0x2d6c, every_host: true, words: POPS_OVERLAP_ID_ZERO },
    Code { len: 12544, fnv: 0x0d3d_a701_c314_2bfc, from: 0x2d70, to: 0x2d74, every_host: true, words: POPS_NO_OVERLAP },
    Code { len: 12544, fnv: 0x0d3d_a701_c314_2bfc, from: 0x2d94, to: 0x2d98, every_host: true, words: POPS_EXIT_ID_S2 },
    Code { len: 12544, fnv: 0x0d3d_a701_c314_2bfc, from: 0x2dc4, to: 0x2dc8, every_host: true, words: POPS_EXIT_ID_S0 },
    // aafcf40b30b9df18 (len 12544, base 0x2d3c)
    Code { len: 12544, fnv: 0x9dae_2159_b3ba_f2da, from: 0x2d3c, to: 0x2d44, every_host: true, words: POPS_PACKER_ZERO },
    Code { len: 12544, fnv: 0x9dae_2159_b3ba_f2da, from: 0x2d4c, to: 0x2d54, every_host: true, words: POPS_WAVE_ID_ONE },
    Code { len: 12544, fnv: 0x9dae_2159_b3ba_f2da, from: 0x2d64, to: 0x2d6c, every_host: true, words: POPS_OVERLAP_ID_ZERO },
    Code { len: 12544, fnv: 0x9dae_2159_b3ba_f2da, from: 0x2d70, to: 0x2d74, every_host: true, words: POPS_NO_OVERLAP },
    Code { len: 12544, fnv: 0x9dae_2159_b3ba_f2da, from: 0x2d94, to: 0x2d98, every_host: true, words: POPS_EXIT_ID_S2 },
    Code { len: 12544, fnv: 0x9dae_2159_b3ba_f2da, from: 0x2dc4, to: 0x2dc8, every_host: true, words: POPS_EXIT_ID_S0 },
    // c1dacd75698a5db8 (len 12544, base 0x2d3c)
    Code { len: 12544, fnv: 0x360c_f888_fda3_ba53, from: 0x2d3c, to: 0x2d44, every_host: true, words: POPS_PACKER_ZERO },
    Code { len: 12544, fnv: 0x360c_f888_fda3_ba53, from: 0x2d4c, to: 0x2d54, every_host: true, words: POPS_WAVE_ID_ONE },
    Code { len: 12544, fnv: 0x360c_f888_fda3_ba53, from: 0x2d64, to: 0x2d6c, every_host: true, words: POPS_OVERLAP_ID_ZERO },
    Code { len: 12544, fnv: 0x360c_f888_fda3_ba53, from: 0x2d70, to: 0x2d74, every_host: true, words: POPS_NO_OVERLAP },
    Code { len: 12544, fnv: 0x360c_f888_fda3_ba53, from: 0x2d94, to: 0x2d98, every_host: true, words: POPS_EXIT_ID_S2 },
    Code { len: 12544, fnv: 0x360c_f888_fda3_ba53, from: 0x2dc4, to: 0x2dc8, every_host: true, words: POPS_EXIT_ID_S0 },
    // c94ff21793ffd81e (len 12544, base 0x2d3c)
    Code { len: 12544, fnv: 0xb9e3_5213_7512_6957, from: 0x2d3c, to: 0x2d44, every_host: true, words: POPS_PACKER_ZERO },
    Code { len: 12544, fnv: 0xb9e3_5213_7512_6957, from: 0x2d4c, to: 0x2d54, every_host: true, words: POPS_WAVE_ID_ONE },
    Code { len: 12544, fnv: 0xb9e3_5213_7512_6957, from: 0x2d64, to: 0x2d6c, every_host: true, words: POPS_OVERLAP_ID_ZERO },
    Code { len: 12544, fnv: 0xb9e3_5213_7512_6957, from: 0x2d70, to: 0x2d74, every_host: true, words: POPS_NO_OVERLAP },
    Code { len: 12544, fnv: 0xb9e3_5213_7512_6957, from: 0x2d94, to: 0x2d98, every_host: true, words: POPS_EXIT_ID_S2 },
    Code { len: 12544, fnv: 0xb9e3_5213_7512_6957, from: 0x2dc4, to: 0x2dc8, every_host: true, words: POPS_EXIT_ID_S0 },
    // f0296ce9fbe481cb (len 12544, base 0x2d3c)
    Code { len: 12544, fnv: 0x6e52_c079_642e_05b6, from: 0x2d3c, to: 0x2d44, every_host: true, words: POPS_PACKER_ZERO },
    Code { len: 12544, fnv: 0x6e52_c079_642e_05b6, from: 0x2d4c, to: 0x2d54, every_host: true, words: POPS_WAVE_ID_ONE },
    Code { len: 12544, fnv: 0x6e52_c079_642e_05b6, from: 0x2d64, to: 0x2d6c, every_host: true, words: POPS_OVERLAP_ID_ZERO },
    Code { len: 12544, fnv: 0x6e52_c079_642e_05b6, from: 0x2d70, to: 0x2d74, every_host: true, words: POPS_NO_OVERLAP },
    Code { len: 12544, fnv: 0x6e52_c079_642e_05b6, from: 0x2d94, to: 0x2d98, every_host: true, words: POPS_EXIT_ID_S2 },
    Code { len: 12544, fnv: 0x6e52_c079_642e_05b6, from: 0x2dc4, to: 0x2dc8, every_host: true, words: POPS_EXIT_ID_S0 },
    // 09cee52e3ebbdf51 (len 13120, base 0x2f94)
    Code { len: 13120, fnv: 0xafe8_a8de_c021_bf16, from: 0x2f94, to: 0x2f9c, every_host: true, words: POPS_PACKER_ZERO },
    Code { len: 13120, fnv: 0xafe8_a8de_c021_bf16, from: 0x2fa4, to: 0x2fac, every_host: true, words: POPS_WAVE_ID_ONE },
    Code { len: 13120, fnv: 0xafe8_a8de_c021_bf16, from: 0x2fbc, to: 0x2fc4, every_host: true, words: POPS_OVERLAP_ID_ZERO },
    Code { len: 13120, fnv: 0xafe8_a8de_c021_bf16, from: 0x2fc8, to: 0x2fcc, every_host: true, words: POPS_NO_OVERLAP },
    Code { len: 13120, fnv: 0xafe8_a8de_c021_bf16, from: 0x2fec, to: 0x2ff0, every_host: true, words: POPS_EXIT_ID_S2 },
    Code { len: 13120, fnv: 0xafe8_a8de_c021_bf16, from: 0x301c, to: 0x3020, every_host: true, words: POPS_EXIT_ID_S0 },
    // 1b1bee1ab00a82b5 (len 13120, base 0x2f94)
    Code { len: 13120, fnv: 0x666d_e27d_4f9d_bbb1, from: 0x2f94, to: 0x2f9c, every_host: true, words: POPS_PACKER_ZERO },
    Code { len: 13120, fnv: 0x666d_e27d_4f9d_bbb1, from: 0x2fa4, to: 0x2fac, every_host: true, words: POPS_WAVE_ID_ONE },
    Code { len: 13120, fnv: 0x666d_e27d_4f9d_bbb1, from: 0x2fbc, to: 0x2fc4, every_host: true, words: POPS_OVERLAP_ID_ZERO },
    Code { len: 13120, fnv: 0x666d_e27d_4f9d_bbb1, from: 0x2fc8, to: 0x2fcc, every_host: true, words: POPS_NO_OVERLAP },
    Code { len: 13120, fnv: 0x666d_e27d_4f9d_bbb1, from: 0x2fec, to: 0x2ff0, every_host: true, words: POPS_EXIT_ID_S2 },
    Code { len: 13120, fnv: 0x666d_e27d_4f9d_bbb1, from: 0x301c, to: 0x3020, every_host: true, words: POPS_EXIT_ID_S0 },
    // 5ac9e7769a54e90c (len 13120, base 0x2f94)
    Code { len: 13120, fnv: 0x05f9_7ee1_33cf_94b3, from: 0x2f94, to: 0x2f9c, every_host: true, words: POPS_PACKER_ZERO },
    Code { len: 13120, fnv: 0x05f9_7ee1_33cf_94b3, from: 0x2fa4, to: 0x2fac, every_host: true, words: POPS_WAVE_ID_ONE },
    Code { len: 13120, fnv: 0x05f9_7ee1_33cf_94b3, from: 0x2fbc, to: 0x2fc4, every_host: true, words: POPS_OVERLAP_ID_ZERO },
    Code { len: 13120, fnv: 0x05f9_7ee1_33cf_94b3, from: 0x2fc8, to: 0x2fcc, every_host: true, words: POPS_NO_OVERLAP },
    Code { len: 13120, fnv: 0x05f9_7ee1_33cf_94b3, from: 0x2fec, to: 0x2ff0, every_host: true, words: POPS_EXIT_ID_S2 },
    Code { len: 13120, fnv: 0x05f9_7ee1_33cf_94b3, from: 0x301c, to: 0x3020, every_host: true, words: POPS_EXIT_ID_S0 },
    // bb3f113d13bd2788 (len 13120, base 0x2f94)
    Code { len: 13120, fnv: 0x3865_f318_9dcb_baa7, from: 0x2f94, to: 0x2f9c, every_host: true, words: POPS_PACKER_ZERO },
    Code { len: 13120, fnv: 0x3865_f318_9dcb_baa7, from: 0x2fa4, to: 0x2fac, every_host: true, words: POPS_WAVE_ID_ONE },
    Code { len: 13120, fnv: 0x3865_f318_9dcb_baa7, from: 0x2fbc, to: 0x2fc4, every_host: true, words: POPS_OVERLAP_ID_ZERO },
    Code { len: 13120, fnv: 0x3865_f318_9dcb_baa7, from: 0x2fc8, to: 0x2fcc, every_host: true, words: POPS_NO_OVERLAP },
    Code { len: 13120, fnv: 0x3865_f318_9dcb_baa7, from: 0x2fec, to: 0x2ff0, every_host: true, words: POPS_EXIT_ID_S2 },
    Code { len: 13120, fnv: 0x3865_f318_9dcb_baa7, from: 0x301c, to: 0x3020, every_host: true, words: POPS_EXIT_ID_S0 },
    // PS_VoxelizeVisiblity (405bfb31f54125ae): park `s59` in unused lane 5 of `v56`
    // instead of lane 3 so lane 3 does not join an opaque scalar with a lane mask.
    // Patches only the lane-selector second word of `v_writelane_b32` (0x2dfc) and
    // `v_readlane_b32` (0x3188).
    Code {
        len: 17024,
        fnv: 0xa936_ffd2_ae90_59be,
        from: 0x2dfc,
        to: 0x2e00,
        every_host: true,
        words: &[
            0x0001_0A3B, // 2dfc lane operand of v_writelane_b32 v56, s59, 5 (was 3)
        ],
    },
    Code {
        len: 17024,
        fnv: 0xa936_ffd2_ae90_59be,
        from: 0x3188,
        to: 0x318c,
        every_host: true,
        words: &[
            0x0001_0B38, // 3188 lane operand of v_readlane_b32 s59, v56, 5 (was 3)
        ],
    },
    // CS_TV_Tiled (5dc3b25986622949): let every active water lane initialize LDS[0]=0,
    // LDS[4]=-1 when thread 0 is a dry pixel (avoids uninitialized LDS on host).
    Code {
        len: 14528,
        fnv: 0xdd96_a4a9_16a1_62b7,
        from: 0x224,
        to: 0x228,
        every_host: true,
        words: &[
            0xBF80_0000, // 224 s_nop 0 (replaces v_cmpx_eq_u32 exec, 0, v19)
        ],
    },
    // TV_Tiled_LocalLights (6f225b641c5b0708): same LDS init guard at 0x238, plus
    // scalar bitmask loop carry in SGPR `s88` instead of VGPR `v105` + `v_readfirstlane_b32`
    // for wave32 hosts (leaving unchanged branch at 0x3034 and nop at 0x303c untouched).
    Code {
        len: 22592,
        fnv: 0x8ea4_3934_218a_8a8f,
        from: 0x238,
        to: 0x23c,
        every_host: true,
        words: &[
            0xBF80_0000, // 238 s_nop 0 (replaces v_cmpx_eq_u32 exec, 0, v19)
        ],
    },
    Code {
        len: 22592,
        fnv: 0x8ea4_3934_218a_8a8f,
        from: 0x3030,
        to: 0x3034,
        every_host: false,
        words: &[
            0xBED8_0300, // 3030 s_mov_b32 s88, s0 (replaces v_mov_b32 v105, s0)
        ],
    },
    Code {
        len: 22592,
        fnv: 0x8ea4_3934_218a_8a8f,
        from: 0x3038,
        to: 0x303c,
        every_host: false,
        words: &[
            0xBED8_0306, // 3038 s_mov_b32 s88, s6 (replaces v_mov_b32 v105, s6)
        ],
    },
    Code {
        len: 22592,
        fnv: 0x8ea4_3934_218a_8a8f,
        from: 0x3040,
        to: 0x3044,
        every_host: false,
        words: &[
            0xBF80_0000, // 3040 s_nop 0 (replaces v_readfirstlane_b32 s88, v105)
        ],
    },
    // CS_TransmissionVolumetrics (6871d6e4b3ac9a10): same LDS init guard on both copies.
    Code {
        len: 44800,
        fnv: 0x19f9_5310_bb6c_3a94,
        from: 0x1c0,
        to: 0x1c4,
        every_host: true,
        words: &[
            0xBF80_0000, // 1c0 s_nop 0 (replaces v_cmpx_eq_u32 exec, 0, v20)
        ],
    },
    Code {
        len: 44800,
        fnv: 0x19f9_5310_bb6c_3a94,
        from: 0x58b8,
        to: 0x58bc,
        every_host: true,
        words: &[
            0xBF80_0000, // 58b8 s_nop 0 (replaces v_cmpx_eq_u32 exec, 0, v20)
        ],
    },
    // CS_TransmissionVolumetrics_VolumePortalsOnly (a10179ab7eda0dc3): same LDS init guard.
    Code {
        len: 44032,
        fnv: 0x3167_8bb5_96b1_579e,
        from: 0x1c0,
        to: 0x1c4,
        every_host: true,
        words: &[
            0xBF80_0000, // 1c0 s_nop 0 (replaces v_cmpx_eq_u32 exec, 0, v19)
        ],
    },
    Code {
        len: 44032,
        fnv: 0x3167_8bb5_96b1_579e,
        from: 0x5728,
        to: 0x572c,
        every_host: true,
        words: &[
            0xBF80_0000, // 5728 s_nop 0 (replaces v_cmpx_eq_u32 exec, 0, v19)
        ],
    },
    // VS_WaterResolveTiled_Variant (24abbd85477b8da6): compute block-corner adjustment
    // `((place + 1) >> 1) & 2` without `vcc` (replaces `0x1a4..0x1d0` and nops `0x1d8`,
    // leaving unchanged `v_mul_legacy_f32` at `0x1d0..0x1d8` untouched).
    Code {
        len: 704,
        fnv: 0x38bf_6bf8_a176_2414,
        from: 0x1a4,
        to: 0x1d0,
        every_host: true,
        words: &[
            0x7E0A_540F, // 1a4 v_rcp_f32 v5, s15 (rescheduled from 0x1a8)
            0x7E02_0D01, // 1a8 v_cvt_f32_u32 v1, v1 (from 0x1ac)
            0x7E04_0D02, // 1ac v_cvt_f32_u32 v2, v2 (from 0x1b0)
            0x2C06_0682, // 1b0 v_lshrrev_b32 v3, 2, v3 (from 0x1b4)
            0x1608_0686, // 1b4 v_mul_u32_u24 v4, 6, v3 (6 * block)
            0x4C06_0900, // 1b8 v_sub_nc_u32 v3, v0, v4 (place in block)
            0x7E08_540E, // 1bc v_rcp_f32 v4, s14 (from 0x1c4)
            0x4A06_0681, // 1c0 v_add_nc_u32 v3, 1, v3
            0x2C06_0681, // 1c4 v_lshrrev_b32 v3, 1, v3
            0x3606_0682, // 1c8 v_and_b32 v3, 2, v3
            0x4A00_0700, // 1cc v_add_nc_u32 v0, v0, v3
        ],
    },
    Code {
        len: 704,
        fnv: 0x38bf_6bf8_a176_2414,
        from: 0x1d8,
        to: 0x1dc,
        every_host: true,
        words: &[
            0xBF80_0000, // 1d8 s_nop 0 (replaces v_cndmask_b32 v0, v0, v7, vcc)
        ],
    },
    // CS_TraceShadowRays_ScreenSpaceOnlyFullRes (eb9a057a81d18c42): shift class-0 shadow
    // atlas value left by 2 for the host atlas layout (`round(63 * sqrt(v)) << 2 | class`),
    // dropping the redundant `s_mov_b64 s[6:7], exec` at 0x60dc and reading `s[36:37]` at
    // 0x6318 (leaving unchanged `s_mov_b64 s[36:37], exec` at 0x60d8 untouched).
    Code {
        len: 29632,
        fnv: 0x40c3_10aa_bce1_82f4,
        from: 0x60dc,
        to: 0x60f0,
        every_host: true,
        words: &[
            0xD54B_0005, // 60dc v_fma_f32 v5, 63.0, v5, 0.5 (shifted up 4 bytes)
            0x03C2_0AFF,
            0x427C_0000,
            0x7E0A_0F05, // 60e8 v_cvt_u32_f32 v5, v5 (shifted up 4 bytes)
            0x340A_0A82, // 60ec v_lshlrev_b32 v5, 2, v5 (host atlas layout, class 0)
        ],
    },
    Code {
        len: 29632,
        fnv: 0x40c3_10aa_bce1_82f4,
        from: 0x6318,
        to: 0x631c,
        every_host: true,
        words: &[
            0xBEFE_0424, // 6318 s_mov_b64 exec, s[36:37] (was s[6:7])
        ],
    },
    // CS_TraceShadowRays_ScreenSpaceOnlyCheckerboard (e6ac855a4cddb16d): same host atlas
    // layout shift; folds two `s_and_b32` ops into one at 0x6cd4 (leaving unchanged
    // `s_mov_b32 s36, exec_lo` at 0x6cd8 untouched) and swaps value/class packing at 0x6f94.
    Code {
        len: 32896,
        fnv: 0x342a_9848_c7dc_1377,
        from: 0x6cd4,
        to: 0x6cd8,
        every_host: true,
        words: &[
            0x8727_7E50, // 6cd4 s_and_b32 s39, s80, exec_lo (folds 0x6cd4 + 0x6cdc)
        ],
    },
    Code {
        len: 32896,
        fnv: 0x342a_9848_c7dc_1377,
        from: 0x6cdc,
        to: 0x6cf0,
        every_host: true,
        words: &[
            0xD54B_0009, // 6cdc v_fma_f32 v9, 63.0, v9, 0.5 (shifted up 4 bytes)
            0x03C2_12FF,
            0x427C_0000,
            0x7E0A_0F09, // 6ce8 v_cvt_u32_f32 v5, v9 (shifted up 4 bytes)
            0x340A_0A82, // 6cec v_lshlrev_b32 v5, 2, v5 (host atlas layout, class 0)
        ],
    },
    Code {
        len: 32896,
        fnv: 0x342a_9848_c7dc_1377,
        from: 0x6f94,
        to: 0x6f9c,
        every_host: true,
        words: &[
            0xD76F_0006, // 6f94 v_lshl_or_b32 v6, v6, 2, v7 (was v6, v7, 6, v6)
            0x041D_0506,
        ],
    },
    // CS_GenerateRayCoords (022eb4531da1421b): guard 2x2 fog tile groups against out-of-grid
    // padding lanes taking compacted list slots, using the grid dimensions as list stride
    // (leaving unchanged opcode word 0x76c of v_cndmask_b32 untouched).
    Code {
        len: 2240,
        fnv: 0x344d_95a2_00f6_26b7,
        from: 0x708,
        to: 0x718,
        every_host: true,
        words: &[
            0xBF88_002A,              // 708 s_cbranch_execz 0x7b4
            0xF424_0318, 0xFA00_0B90, // 70c s_buffer_load_dwordx2 s[12:13], s[48:51], 0xb90
            0xBF8C_C07F,              // 714 s_waitcnt lgkmcnt(0)
        ],
    },
    Code {
        len: 2240,
        fnv: 0x344d_95a2_00f6_26b7,
        from: 0x750,
        to: 0x75c,
        every_host: true,
        words: include!("fog_tile_bounds.rs"),
    },
    Code {
        len: 2240,
        fnv: 0x344d_95a2_00f6_26b7,
        from: 0x770,
        to: 0x780,
        every_host: true,
        words: &[
            0x0011_0081,              // 770 operand word of v_cndmask_b32 v2, 1, 0, s4
            0xD76F_0000, 0x0415_2100, // 774 v_lshl_or_b32 v0, v0, 16, v5
            0x7E02_0280,              // 77c v_mov_b32 v1, 0
        ],
    },
    Code {
        len: 2240,
        fnv: 0x344d_95a2_00f6_26b7,
        from: 0x798,
        to: 0x79c,
        every_host: true,
        words: &[
            0x9304_0D0C, // 798 s_mul_i32 s4, s12, s13
        ],
    },
]
}
