// The entries of `by_hash::CABLE_AA`: data only, read by the code there (which says what an
// entry means); not part of the translator's identity (`crate::sources`): each program's cache
// key takes what applies to it (`crate::emit::rules_for`).
//
// Main-camera cable mesh shaders (`MSNC_VS_Cable_*` and subdivided companion `Ms` shaders).
// Excludes mirror reflection and shadow passes (which render independently of the upscaler).
//
// For both frames the projected radius p becomes p + 0.5 * saturate(p) before unprojection.
// mul_cov sets the scale K in radius / max(radius, depth / K) (straight 0x734..0x7f4,
// subdivided 0x8dc..0x980). Keep all three in output pixels. The shader still combines
// that capped term with its distance and material floors before exporting param0.w.
&[
    // MSNC_VS_Cable_268cf7a5_Wrapped (Forward + AlphaPrepass)
    (0xec396a1835040cda, CableAa { mul_cur: 0x3a8, mul_prev: 0x568, mul_cov: 0x704 }),
    // MSNC_VS_Cable_da99eb95_Wrapped (Deferred G-buffer)
    (0x38ad582f523fd7cf, CableAa { mul_cur: 0x3a8, mul_prev: 0x568, mul_cov: 0x704 }),
    // Curved/subdivided companion Ms (paired with PS_Cable_c1b6bb00 / AlphaPrepass_c1b6bb00)
    (0xf973921e76cf2587, CableAa { mul_cur: 0x55c, mul_prev: 0x710, mul_cov: 0x8b4 }),
    // Curved/subdivided companion Ms (paired with PS_Cable_Deferred_3fc24fd1)
    (0x29fd13ee162eb134, CableAa { mul_cur: 0x55c, mul_prev: 0x710, mul_cov: 0x8b4 }),
]
