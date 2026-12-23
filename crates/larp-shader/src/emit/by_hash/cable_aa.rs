// The entries of `by_hash::CABLE_AA`: data only, read by the code there (which says what an
// entry means); not part of the translator's identity (`crate::sources`): each program's cache
// key takes what applies to it (`crate::emit::rules_for`).
//
// Main-camera cable mesh shaders (`MSNC_VS_Cable_*` and subdivided companion `Ms` shaders).
// Excludes mirror reflection and shadow passes (which render independently of the upscaler).
//
// The offset is that of the multiply that makes the coverage scale K, the material's gain (the
// render height) times the projection's vertical scale: coverage is the wire's DIAMETER in render
// pixels, radius / max(radius, depth / K) (straight 0x734..0x7f4, subdivided 0x8dc..0x980), so
// K times output / render height gives the coverage of a native picture. The shader still
// combines that capped term with its distance and material floors before exporting param0.w.
//
// The strip's width takes no scale: the projected radius p, padded to p + 0.5 * saturate(p), is in
// pixels of a 1280-line picture whatever the render height (a gain of 640, captured at 480 to
// 1440 lines), so the strip already is as wide as in a native picture.
&[
    // MSNC_VS_Cable_268cf7a5_Wrapped (Forward + AlphaPrepass)
    (0xec396a1835040cda, 0x704),
    // MSNC_VS_Cable_da99eb95_Wrapped (Deferred G-buffer)
    (0x38ad582f523fd7cf, 0x704),
    // Curved/subdivided companion Ms (paired with PS_Cable_c1b6bb00 / AlphaPrepass_c1b6bb00)
    (0xf973921e76cf2587, 0x8b4),
    // Curved/subdivided companion Ms (paired with PS_Cable_Deferred_3fc24fd1)
    (0x29fd13ee162eb134, 0x8b4),
]
