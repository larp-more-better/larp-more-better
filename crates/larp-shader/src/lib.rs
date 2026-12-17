//! Xbox Series shaders to host shaders.
//!
//! An Xbox Series shader is a standard DXBC container ([`dxbc`]). Its `DXIL`
//! part ([`dxil`]) may carry Xbox additions around the LLVM bitcode: an
//! `XDAT` table before it indexing blobs after it, among them `xbop`
//! (compiler options) and the zlib-compressed GFX10 code. The bitcode may use
//! console-only intrinsics, so the GFX10 code is translated in general.

pub mod bvh;
pub mod dxbc;
pub mod det;
pub mod dxil;
pub mod emit;
pub mod gfx10;
pub mod io;
pub mod ir;
pub mod native;
pub mod resource;
pub mod spill;
pub mod structure;
mod tile_alloc;

pub use dxbc::{Container, FourCC, Part};
pub use dxil::{DxilProgram, ShaderKind, XboxExtras};
pub use native::{
    HwStage, NativeProgram, ResourceType, RootParam, RootType, UsedResource, native_programs,
};

// Adapted from hodenbaer's #1505 (bbc4959765855a2c1938f800e5d4c37eae6aa3af).
/// Pipeline workers catch translation panics and reuse the thread. Restore
/// each temporary mode on unwind too, before another shader can inherit it.
pub(crate) fn with_translation_setting<T: Copy + 'static, R>(
    key: &'static std::thread::LocalKey<std::cell::Cell<T>>,
    value: T,
    f: impl FnOnce() -> R,
) -> R {
    struct Restore<'a, T: Copy>(&'a std::cell::Cell<T>, T);
    impl<T: Copy> Drop for Restore<'_, T> {
        fn drop(&mut self) {
            self.0.set(self.1);
        }
    }

    key.with(|cell| {
        let _restore = Restore(cell, cell.replace(value));
        f()
    })
}

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum ShaderError {
    #[error("not a DXBC container")]
    NotDxbc,
    #[error("malformed shader: {0}")]
    Malformed(&'static str),
    #[error("GFX10 code at {offset:#x}: {reason}")]
    Isa { offset: usize, reason: &'static str },
    /// Valid code the translator cannot handle yet: an opcode name or a construct.
    #[error("GFX10 code at {offset:#x}: {what} is not supported")]
    Unsupported { offset: usize, what: &'static str },
}

include!(concat!(env!("OUT_DIR"), "/translator_digest.rs"));

/// The translator's own sources under `src/`, normalized into [`TRANSLATOR_DIGEST`]: what a
/// translation kept on disk is keyed by (`larp-gpu` `shader_cache`).
pub fn sources() -> &'static [&'static str] {
    SOURCE_LIST
}

/// Sources reached only by programs a gate in [`emit::rules_for`] admits: each one's
/// [`SCOPED_DIGESTS`] entry keys only those programs.
pub fn scoped_sources() -> &'static [&'static str] {
    SCOPED_SOURCE_LIST
}

/// The rules by hash tables, keyed by their values per program ([`emit::rules_for`]).
pub fn data_sources() -> &'static [&'static str] {
    DATA_SOURCE_LIST
}

/// Test-only and host-only sources that no translation runs.
pub fn aux_sources() -> &'static [&'static str] {
    AUX_SOURCE_LIST
}

/// The switches the translation of a shader reads (`LARP_...`): part of
/// what a kept translation was made with.
pub const SWITCHES: &[&str] = &[
    "LARP_DARK_EDGES",
    "LARP_BOUNDED_LOOPS",
    "LARP_E3_DEMAND_SINK",
    "LARP_E3_FMAD_CONTRACT",
    "LARP_E3_LOAD_VEC_WIDE",
    "LARP_E3_MESH_FOLD_DYN",
    "LARP_E3_NATIVE_F16_EXT",
    "LARP_E3_UNIFORM_VIEWID",
    "LARP_W32_PRESSURE_HOIST",
    "LARP_LEGACY_MUL_ZERO_SIGN",
    "LARP_W32_PRESSURE_V2",
    "LARP_NV_UNIFORM_SIZE_VIEW",
    "LARP_F16_SSA",
    "LARP_FLM_FMAD",
    "LARP_W32_CBV_REMAT",
    "LARP_W4_BYTE_LOOP",
    "LARP_W4_EARLY_COUNTS",
    "LARP_MESH_GUARD_MERGE",
    "LARP_W4_TABLE_SPAN",
    "LARP_W4_CLIFF",
    "LARP_GFX_ULDC_PS_S2_CAP",
    "LARP_GFX_ULDC_S3",
    "LARP_CS_CANON_ROOT",
    "LARP_CS_S23_SINGLE_BANK",
    "LARP_CS_SINGLE_ROOT",
    "LARP_FLAT_TABLE_ULDC",
    "LARP_GFX_STATIC_SAMPLER_ROOT",
    "LARP_HOST_NATIVE_16BIT",
    "LARP_PROMO_CBV_ULDC",
    "LARP_PROMO_WINDOW",
    "LARP_ULDC_COMPUTE_ONLY",
    "LARP_BVH_FENCES",
    "LARP_F16_NATIVE",
    "LARP_FLM3",
    "LARP_HEAP_FIRST_LANE",
    "LARP_HOST_FLOAT",
    "LARP_INTERP_HIGH_HALF",
    "LARP_LICM_CBUF",
    "LARP_LOOP_REPORT",
    "LARP_MESH_EDGE_FLAGS",
    "LARP_MESH_EXACT",
    "LARP_NATIVE_F16",
    "LARP_NO_LIVE_QUADS",
    "LARP_OPT_ACTIVE",
    "LARP_OPT_BISECT",
    "LARP_SHADER_D2",
    "LARP_SHADER_DENSE_USER_DATA",
    "LARP_SHADER_LOOP_LIMIT",
    "LARP_SHADER_OPT",
    "LARP_SHADER_SINK_LCA",
    "LARP_TILED_SHADOWS",
    "LARP_TILE_ALLOC_PATCH",
    "LARP_TILE_BALANCE_CLAMP",
];

const TYPED_SWITCHES: &[&str] = &[
    "LARP_BVH_FENCES",
    "LARP_HEAP_FIRST_LANE",
    "LARP_HOST_FLOAT",
    "LARP_NO_LIVE_QUADS",
    "LARP_SHADER_DENSE_USER_DATA",
    "LARP_SHADER_LOOP_LIMIT",
    "LARP_SHADER_OPT",
];

/// The set [`SWITCHES`] a kept translation is keyed by, with their raw values from `var`; those keyed
/// through their reader's typed value are left out, so set to their default they key as unset.
pub fn switch_values(var: impl Fn(&str) -> Option<std::ffi::OsString>) -> Vec<(&'static str, Vec<u8>)> {
    SWITCHES
        .iter()
        .filter(|name| !TYPED_SWITCHES.contains(name))
        .filter_map(|&name| Some((name, var(name)?.into_encoded_bytes())))
        .collect()
}

#[cfg(test)]
mod switch_tests {
    use super::*;
    use std::collections::BTreeMap;
    use std::ffi::OsString;

    fn values(set: &[(&str, &str)]) -> Vec<(&'static str, Vec<u8>)> {
        let env: BTreeMap<String, OsString> = set.iter().map(|(k, v)| ((*k).to_owned(), OsString::from(v))).collect();
        switch_values(|name| env.get(name).cloned())
    }

    #[test]
    fn typed_switches_are_switches() {
        for name in TYPED_SWITCHES {
            assert!(SWITCHES.contains(name), "{name}");
        }
    }

    #[test]
    fn unset_and_default_typed_switches_key_alike_and_raw_ones_key_by_value() {
        assert!(values(&[]).is_empty());
        for name in TYPED_SWITCHES {
            assert!(values(&[(name, "1")]).is_empty(), "{name}");
        }
        assert_eq!(values(&[("LARP_FLM3", "1")]), [("LARP_FLM3", b"1".to_vec())]);
        assert_ne!(values(&[("LARP_FLM3", "1")]), values(&[("LARP_FLM3", "0")]));
        assert_ne!(values(&[("LARP_FLM3", "")]), values(&[]));
        assert_eq!(values(&[("LARP_NOT_A_SWITCH", "1")]), values(&[]));
        for dense in ["0", "1", "off"] {
            assert!(values(&[("LARP_SHADER_DENSE_USER_DATA", dense)]).is_empty(), "{dense}");
        }
        let both = values(&[("LARP_SHADER_SINK_LCA", "0"), ("LARP_CS_SINGLE_ROOT", "1")]);
        assert_eq!(both, [("LARP_CS_SINGLE_ROOT", b"1".to_vec()), ("LARP_SHADER_SINK_LCA", b"0".to_vec())]);
    }
}

#[cfg(test)]
mod translation_setting_tests {
    use std::cell::Cell;
    use std::panic::{AssertUnwindSafe, catch_unwind};

    thread_local! {
        static TEST_SETTING: Cell<u32> = const { Cell::new(7) };
    }

    #[test]
    fn with_translation_setting_restores_on_return_and_unwind() {
        assert_eq!(TEST_SETTING.get(), 7);
        let out = crate::with_translation_setting(&TEST_SETTING, 42, || {
            assert_eq!(TEST_SETTING.get(), 42);
            let inner = catch_unwind(AssertUnwindSafe(|| {
                crate::with_translation_setting(&TEST_SETTING, 99, || {
                    assert_eq!(TEST_SETTING.get(), 99);
                    panic!("unwind inside nested setting");
                });
            }));
            assert!(inner.is_err());
            assert_eq!(TEST_SETTING.get(), 42);
            123
        });
        assert_eq!(out, 123);
        assert_eq!(TEST_SETTING.get(), 7);
    }

    #[test]
    fn ir_translation_settings_restore_on_unwind() {
        assert!(!crate::ir::stall_guard_off());
        assert!(!crate::ir::gone_on());
        assert!(!crate::ir::loops_open());

        let r = catch_unwind(AssertUnwindSafe(|| {
            crate::ir::without_stall_guard(|| {
                assert!(crate::ir::stall_guard_off());
                crate::ir::note_still_wide();
                panic!("stall guard unwind");
            })
        }));
        assert!(r.is_err());
        assert!(!crate::ir::stall_guard_off());
        let (_, wide_after) = crate::ir::without_stall_guard(|| ());
        assert!(!wide_after);

        let r = catch_unwind(AssertUnwindSafe(|| {
            crate::ir::with_gone(true, || {
                assert!(crate::ir::gone_on());
                panic!("gone unwind");
            })
        }));
        assert!(r.is_err());
        assert!(!crate::ir::gone_on());

        let r = catch_unwind(AssertUnwindSafe(|| {
            crate::ir::with_loops_open(true, || {
                assert!(crate::ir::loops_open());
                panic!("loops_open unwind");
            })
        }));
        assert!(r.is_err());
        assert!(!crate::ir::loops_open());
    }
}
