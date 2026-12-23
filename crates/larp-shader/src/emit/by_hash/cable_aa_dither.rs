// The entries of `by_hash::CABLE_AA_DITHER`: data only, read by the code there (which says
// what an entry means); not part of the translator's identity (`crate::sources`): each
// program's cache key takes what applies to it (`crate::emit::rules_for`).
//
// Main-camera deferred cable pixel shaders (`PS_Cable_Deferred_*`).
// Offset `0x98` is the final `v_fract_f32 v4, v4` of Jimenez Interleaved Gradient Noise
// immediately before `0x9c: v_cmpx_gt_f32 exec, v4, v7` (stochastic alpha-discard).
// Rotate the final noise threshold here so the original temporal offset still applies.
&[
    // PS_Cable_Deferred_da99eb95_Wrapped
    (0xd42a2d8a9d2c954a, 0x98),
    // PS_Cable_Deferred_3fc24fd1_Wrapped
    (0xff25dd14b2e3c94b, 0x98),
]
